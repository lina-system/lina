//! A code task on a Forge area repository run by a node that has only its own credentials (lina#2084): the node reaches
//! the repository through the core, and the core lets it read that repository and write the run's own branch, no more.

use reqwest::Method;

use super::lina_node::{git, tip};
use super::*;

const AREA: &str = "album";
const SCRIPT: &str = "echo hello > hello.txt; git add hello.txt; git commit -qm 'Add hello'; printf 'result: done\\nstands: Added.\\nnext: Review.\\n' > RESULT.md";

/// Git on the node's path, which notes what it was given before it runs the real one.
const NOTING: &str = r#"#!/bin/sh
printf '%s\n' "$*" >> "$0.args"
[ -z "$LINA_GIT_HEADER_CLAIM" ] || printf '%s\n' "$LINA_GIT_HEADER_CLAIM" >> "$0.claims"
printf '%s\n' "${LINA_GIT_HEADER_CLAIM:+headers }$(pwd -P) $*" >> "$0.calls"
exec /usr/bin/git "$@"
"#;

/// Git on the core's path: while `hold` stands beside it, it waits with a node's push before the real one takes it, and
/// while `stuck` does, it never comes to move a branch.
const WAITING: &str = r#"#!/bin/sh
at=$(dirname "$0")
case " $* " in
*" --advertise-refs "*) ;;
*" receive-pack "*) [ ! -e "$at/hold" ] || { touch "$at/inside"; while [ -e "$at/hold" ]; do sleep 0.05; done; } ;;
*" update-ref "*) [ ! -e "$at/stuck" ] || exec sleep 600 ;;
esac
exec /usr/bin/git "$@"
"#;

/// A core whose Forge is a folder of its own machine, with the area repository [`AREA`], one that is no area's, and one
/// outside the Forge's folder.
struct Area {
    h: Harness,
    forge: Scratch,
}

impl Area {
    async fn new(name: &str) -> Self {
        let forge = Scratch::new(&format!("{name}-forge"));
        let seed = lina_node::origin(&forge.0);
        let held = forge.0.join("held");
        fs::create_dir_all(held.join("x")).unwrap();
        fs::rename(&seed, held.join("album.git")).unwrap();
        git(
            &forge.0,
            &["clone", "-q", "--bare", "seed", "held/unlisted.git"],
        );
        git(&forge.0, &["clone", "-q", "--bare", "seed", "private.git"]);
        let home = forge.0.join("core");
        fs::create_dir_all(&home).unwrap();
        let url = format!("file://{}/held/{{repo}}.git", forge.0.display());
        let bin = forge.0.join("bin");
        fs::create_dir_all(&bin).unwrap();
        lina_node::install(&bin, "git", WAITING);
        let path = format!("{}:{}", bin.display(), std::env::var("PATH").unwrap());
        let vars = [("LINA_HOME", home.to_str().unwrap()), ("PATH", &path)];
        let args = ["--forge", url.as_str(), "--lease", "30"];
        let h = Harness::start(name, |db, magpie| Core::launch(db, magpie, &vars, &args)).await;
        let area = Self { h, forge };
        area.remember(AREA).await;
        area
    }

    async fn remember(&self, area: &str) {
        let sql = "INSERT INTO goals.area_repos (area) VALUES ($1)";
        self.h
            .shared(async |tx| Ok(tx.execute(sql, &[&area]).await?))
            .await;
    }

    fn bare(&self) -> PathBuf {
        self.forge.0.join("held/album.git")
    }

    /// The pushes the core keeps on its disk while it reads them.
    fn staged(&self) -> usize {
        let Ok(entries) = fs::read_dir(self.forge.0.join("core/forge")) else {
            return 0;
        };
        entries
            .flatten()
            .filter(|entry| entry.path().join("push").is_file())
            .count()
    }

    async fn queue(&self, repo: &str, brief: &str) -> (TaskId, RunId) {
        let kind = TaskKind::Code {
            repo: repo.to_owned(),
            base: Some("main".to_owned()),
        };
        let (_, task, run) = self
            .h
            .queue_one(
                "album",
                TaskOpts {
                    kind,
                    brief,
                    ..Default::default()
                },
            )
            .await;
        (task, run)
    }
}

/// Every file under `folder` that holds `needle`; each one does when it is empty.
fn holding(folder: &Path, needle: &str) -> Vec<PathBuf> {
    let mut found = Vec::new();
    for entry in fs::read_dir(folder).unwrap() {
        let path = entry.unwrap().path();
        let meta = fs::symlink_metadata(&path).unwrap();
        if meta.is_dir() {
            found.extend(holding(&path, needle));
        } else if meta.is_file()
            && (needle.is_empty()
                || fs::read(&path)
                    .unwrap()
                    .windows(needle.len())
                    .any(|at| at == needle.as_bytes()))
        {
            found.push(path);
        }
    }
    found
}

#[tokio::test]
async fn a_node_with_only_its_own_credentials_clones_pushes_and_its_branch_is_merged() {
    let area = Area::new("area_repository").await;
    let h = &area.h;
    let (_, token) = h.join("box").await;
    h.install("git", NOTING);
    // A Git that takes hooks from the settings of its user runs this one when it pushes.
    let hook = "#!/bin/sh\n[ -z \"$LINA_GIT_HEADER_CLAIM\" ] || : > \"$0.saw\"\n";
    h.install("hook", hook);
    let settings = h.dir("settings");
    let hook = format!(
        "[hook \"h\"]\n\tcommand = {}\n\tevent = pre-push\n",
        h.bin.join("hook").display()
    );
    fs::write(&settings, hook).unwrap();
    let node = lina_node::Runner::start_with_env(
        &h.dir("box"),
        lina_node::base(&h.core),
        &token,
        1,
        &h.bin,
        &[],
        &[("GIT_CONFIG_GLOBAL", settings.to_str().unwrap())],
    );

    // An attempt that fails after a commit, which its node pushes; the next one goes on in the same folder.
    let stops = "echo first > first.txt; git add first.txt; git commit -qm first; exit 3";
    let (task, first) = area.queue(AREA, stops).await;
    let (cause, _, _, pushed) = h.reaches(first, "rejected").await;
    assert_eq!(cause, "exit: the run exited with code 3");
    let next = h
        .queue_run(task, &format!("test -f first.txt; {SCRIPT}"), None)
        .await;
    let (cause, exit_code, _, head) = h.reaches(next, "unverified").await;
    assert_eq!(exit_code, Some(0), "{cause}");
    let parent = git(&area.bare(), &["rev-parse", &format!("{}^", head.unwrap())]);
    assert_eq!(Some(parent), pushed);

    let address = format!("file://{}", area.bare().display());
    for (name, repo) in [("named", AREA), ("addressed", address.as_str())] {
        let before = tip(&area.bare(), "main").unwrap();
        let script = format!("echo {name} > {name}.txt; git add {name}.txt; {SCRIPT}");
        let (task, run) = area.queue(repo, &script).await;
        let (cause, exit_code, _, head) = h.reaches(run, "unverified").await;
        assert_eq!(exit_code, Some(0), "{cause}");
        let head = head.unwrap();
        let branch = format!("lina/{}", task.0);
        assert_eq!(tip(&area.bare(), &branch).as_ref(), Some(&head));

        let checks: Vec<(String, bool)> = h
            .shared(async |tx| {
                let sql = "SELECT name, passed FROM goals.pull_request_checks
                    WHERE run_id = $1 AND head = $2 ORDER BY name";
                let rows = tx.query(sql, &[&run.0, &head]).await?;
                Ok(rows.iter().map(|r| (r.get(0), r.get(1))).collect())
            })
            .await;
        let green = ["changes", "merges", "pushed"].map(|name| (name.to_owned(), true));
        assert_eq!(checks, green);

        h.shared(async |tx| {
            let by = AgentId::new("alpha");
            goals::run_verdict(tx, run, &by, goals::Verdict::Accepted, "it is there").await
        })
        .await;
        eventually("the core never merged the branch", async || {
            let merged = tip(&area.bare(), "main").unwrap();
            (merged != before).then(|| {
                let parents = git(&area.bare(), &["rev-list", "--parents", "-n1", &merged]);
                assert_eq!(parents, format!("{merged} {before} {head}"));
            })
        })
        .await;
    }

    // Stopped, so that no file is written or removed while they are read.
    drop(node);
    let folder = h.dir("box");
    let at_core = area.forge.0.to_str().unwrap();
    assert_eq!(holding(&folder, at_core), [] as [PathBuf; 0]);
    assert_eq!(holding(&folder, &token), [folder.join("state.json")]);
    let args = fs::read_to_string(h.bin.join("git.args")).unwrap();
    assert!(
        args.contains("clone") && args.contains("/repository"),
        "{args}"
    );
    assert!(!args.contains(&token) && !args.contains(at_core), "{args}");
    assert!(!h.bin.join("hook.saw").exists(), "a hook got the headers");
    // Every git that talks to the core has the headers and runs in a folder of the node's own, and no other has them.
    let calls = fs::read_to_string(h.bin.join("git.calls")).unwrap();
    let talks = [
        " clone --",
        " fetch origin",
        " ls-remote origin",
        " push --no-follow-tags origin",
    ];
    for talk in talks {
        assert!(calls.lines().any(|call| call.contains(talk)), "no{talk}");
    }
    for call in calls.lines() {
        let own = call.contains("/box/seals/") && call.contains("core.hooksPath=/dev/null");
        let talks = own && talks.iter().any(|talk| call.contains(talk));
        assert_eq!(call.starts_with("headers "), talks, "{call}");
    }
    let claims = fs::read_to_string(h.bin.join("git.claims")).unwrap();
    for claim in claims.lines() {
        let claim = claim.strip_prefix("x-lina-claim: ").unwrap();
        assert!(!args.contains(claim), "{args}");
        assert_eq!(holding(&folder.join("tasks"), claim), [] as [PathBuf; 0]);
    }
}

/// Where [`Hold::git`] notes the headers it sent, in the folder it ran in.
const TRACE: &str = "curl-trace";

/// One node's hold of one run, as it asks the core for the run's repository.
#[derive(Clone)]
struct Hold {
    url: String,
    token: String,
    claim: String,
}

impl Hold {
    /// Git as a node runs it. [`lina_node::git`] fails the test when git fails, and here that is what is looked for.
    fn git(&self, dir: &Path, args: &[&str]) -> (bool, String) {
        let header = format!("http.{}.extraHeader", self.url);
        let out = Command::new("git")
            .arg(format!("--config-env={header}=NODE"))
            .arg(format!("--config-env={header}=CLAIM"))
            .args(args)
            .current_dir(dir)
            .env("NODE", format!("Authorization: Bearer {}", self.token))
            .env("CLAIM", format!("x-lina-claim: {}", self.claim))
            .env("GIT_TERMINAL_PROMPT", "0")
            .env("GIT_TRACE_CURL", dir.join(TRACE))
            .env("GIT_TRACE_CURL_NO_DATA", "1")
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .output()
            .unwrap();
        let said = String::from_utf8_lossy(&out.stderr).into_owned();
        (out.status.success(), said)
    }

    fn ask(&self, method: Method, path: &str) -> reqwest::RequestBuilder {
        lina_core::http_client::new()
            .request(method, format!("{}{path}", self.url))
            .bearer_auth(&self.token)
            .header("x-lina-claim", &self.claim)
    }

    /// The status of each request a node can make for a repository: to read it, then to write it.
    async fn statuses(&self) -> [StatusCode; 4] {
        let refs = |service| self.ask(Method::GET, &format!("/info/refs?service={service}"));
        let post = |service| self.ask(Method::POST, &format!("/{service}")).body("0000");
        let mut statuses = [StatusCode::OK; 4];
        for (status, request) in statuses.iter_mut().zip([
            refs("git-upload-pack"),
            post("git-upload-pack"),
            refs("git-receive-pack"),
            post("git-receive-pack"),
        ]) {
            *status = request.send().await.unwrap().status();
        }
        statuses
    }
}

/// A node that took one run and does not start it by itself.
struct Taken {
    node: ScriptedRunner,
    prepare: Value,
    hold: Hold,
}

impl Taken {
    async fn of(area: &Area, token: &str) -> Self {
        Self::by(area, token, lina_core::VERSION, true).await
    }

    /// By a node of the build `build`, which knows the repositories the core serves or was made before them.
    async fn by(area: &Area, token: &str, build: &str, knows: bool) -> Self {
        let node = area.h.scripted(token);
        let mut poll =
            json!({"build": build, "room": 1, "tools": ["claude"], "claims": [], "facts": facts()});
        if knows {
            poll["accepts_core_repository"] = json!(true);
        }
        let prepare = Self::post(&node, &poll).await["prepare"].take();
        let field = |name: &str| prepare[name].as_str().unwrap().to_owned();
        let hold = Hold {
            url: format!("{}/runs/{}/repository", node.base, field("run")),
            token: token.to_owned(),
            claim: field("claim"),
        };
        Self {
            node,
            prepare,
            hold,
        }
    }

    async fn post(node: &ScriptedRunner, body: &Value) -> Value {
        let poll = node.client.post(format!("{}/poll", node.base));
        let answer = poll.bearer_auth(&node.token).json(body).send();
        let answer = answer.await.unwrap();
        assert_eq!(answer.status(), StatusCode::OK);
        answer.json().await.unwrap()
    }

    async fn start(&self) -> Value {
        self.start_on(lina_core::VERSION).await
    }

    async fn start_on(&self, build: &str) -> Value {
        let p = &self.prepare;
        let observed = json!({"engine": null, "protocol": null, "node": build,
            "setup": p["setup"], "kit": p["kit"], "checkout": "a".repeat(40)});
        let start = json!({"start": {"run": p["run"], "claim": p["claim"], "observed": observed}});
        let run = Self::post(&self.node, &start).await["run"].take();
        assert!(run.is_object(), "the run did not start");
        run
    }
}

fn refs(repo: &Path) -> String {
    git(repo, &["for-each-ref"])
}

/// The first bytes of a push that moves `branch` from `old` to `new`, before its pack.
fn moving(old: &str, new: &str, branch: &str) -> Vec<u8> {
    let line = format!("{old} {new} refs/heads/{branch}\0 report-status\n");
    format!("{:04x}{line}0000", line.len() + 4).into_bytes()
}

/// The pack of all `commit` reaches in `clone`.
fn pack(clone: &Path, commit: &str) -> Vec<u8> {
    let made = Command::new("sh")
        .args(["-c", "echo $0 | git pack-objects -q --stdout --revs"])
        .arg(commit)
        .current_dir(clone)
        .output()
        .unwrap();
    assert!(made.status.success());
    made.stdout
}

const UNBORN: &str = "0000000000000000000000000000000000000000";

/// A push whose bytes the test sends one part at a time.
struct Slow {
    send: tokio::sync::mpsc::Sender<Vec<u8>>,
    answer: tokio::task::JoinHandle<reqwest::Result<reqwest::Response>>,
}

impl Slow {
    async fn begin(hold: &Hold, first: Vec<u8>) -> Self {
        let (send, receive) = tokio::sync::mpsc::channel(1);
        let body = futures_util::stream::unfold(receive, |mut receive| async move {
            let part: Vec<u8> = receive.recv().await?;
            Some((Ok::<_, std::io::Error>(part), receive))
        });
        let push = hold
            .ask(Method::POST, "/git-receive-pack")
            .body(reqwest::Body::wrap_stream(body));
        let answer = tokio::spawn(push.send());
        send.send(first).await.unwrap();
        Self { send, answer }
    }

    /// The answer the core gives while the push still stands open.
    async fn answered(&mut self) -> StatusCode {
        let answer = tokio::time::timeout(Duration::from_secs(30), &mut self.answer).await;
        let answer = answer.expect("the core went on waiting for the push");
        answer.unwrap().unwrap().status()
    }
}

const STALE: [StatusCode; 4] = [StatusCode::CONFLICT; 4];

#[tokio::test]
async fn a_node_reads_the_repository_of_the_run_it_holds_and_moves_only_the_run_s_branch_forward() {
    let area = Area::new("area_push").await;
    let (_, token) = area.h.join("box").await;
    let (task, _) = area.queue(AREA, SCRIPT).await;
    let taken = Taken::of(&area, &token).await;
    let hold = &taken.hold;
    assert_eq!(taken.prepare["repo"], AREA);
    assert_eq!(taken.prepare["repo_from_core"], true);
    let branch = format!("lina/{}", task.0);

    // Both versions of the protocol, before the run is started: that is when a node clones.
    let dir = area.h.dir("client");
    fs::create_dir_all(&dir).unwrap();
    for version in ["0", "2"] {
        let protocol = format!("protocol.version={version}");
        let (cloned, said) = hold.git(&dir, &["-c", &protocol, "clone", "-q", &hold.url, version]);
        assert!(cloned, "{said}");
        let head = git(&dir.join(version), &["rev-parse", "origin/main"]);
        assert_eq!(Some(head), tip(&area.bare(), "main"));
    }
    let clone = dir.join("2");
    let commit = |name: &str, bytes: &[u8]| {
        fs::write(clone.join(name), bytes).unwrap();
        git(&clone, &["add", name]);
        git(&clone, &["commit", "-qm", name]);
        git(&clone, &["rev-parse", "HEAD"])
    };
    commit("one.txt", b"one\n");
    let own = format!("HEAD:refs/heads/{branch}");
    let before = refs(&area.bare());
    let (pushed, said) = hold.git(&clone, &["push", "origin", &own]);
    assert!(!pushed && said.contains("409"), "not started: {said}");
    assert_eq!(refs(&area.bare()), before);

    let given = taken.start().await;
    let brief = given["brief"].as_str().unwrap();
    assert!(brief.contains("Repository: album\n"), "{brief}");
    let next = format!("HEAD:refs/heads/{branch}-2");
    let root = git(&clone, &["commit-tree", "HEAD^{tree}", "-m", "Root"]);
    let rewritten = format!("+{root}:refs/heads/main");
    for refused in [
        &["HEAD:refs/heads/main"][..],
        &[&rewritten],
        &["HEAD:refs/heads/lina/53db65d3-e140-4bf9-94f3-98746a4e216b"],
        &[&next],
        &["HEAD:refs/tags/one"],
        &[&own, "HEAD:refs/heads/second"],
        &[":refs/heads/feature"],
    ] {
        let (pushed, said) = hold.git(&clone, &[&["push", "origin"], refused].concat());
        assert!(!pushed && said.contains("403"), "{refused:?}: {said}");
        assert_eq!(refs(&area.bare()), before, "{refused:?}");
    }

    // Over a mebibyte git sends the push in chunks, after an empty push that asks whether it may.
    let big: Vec<u8> = (0..3_u32 << 18)
        .flat_map(|n| n.wrapping_mul(2_654_435_761).to_le_bytes())
        .collect();
    let first = commit("big.bin", &big);
    let (pushed, said) = hold.git(&clone, &["push", "origin", &own]);
    assert!(pushed, "{said}");
    assert_eq!(tip(&area.bare(), &branch), Some(first.clone()));

    let (deleted, said) = hold.git(
        &clone,
        &["push", "origin", &format!(":refs/heads/{branch}")],
    );
    assert!(!deleted && said.contains("403"), "{said}");
    git(&clone, &["commit", "-q", "--amend", "-m", "Another"]);
    let (forced, said) = hold.git(&clone, &["push", "origin", &format!("+{own}")]);
    assert!(!forced && said.contains("non-fast-forward"), "{said}");
    assert_eq!(tip(&area.bare(), &branch), Some(first.clone()));
    let kept = holding(&area.bare(), "");
    for n in 0..3_u8 {
        commit("other.bin", &[&[n], &big[..]].concat());
        let (forced, said) = hold.git(&clone, &["push", "origin", &format!("+{own}")]);
        assert!(!forced && said.contains("non-fast-forward"), "{said}");
        assert_eq!(holding(&area.bare(), ""), kept, "refused push {n}");
    }
    // Its new commit is where the branch is already, so only the old one tells that git refused it.
    let mut refused = Vec::new();
    for (n, old) in [(3_u8, root.as_str()), (4, UNBORN)] {
        let other = commit("other.bin", &[&[n], &big[..]].concat());
        let kept = holding(&area.bare(), "");
        let body = [moving(old, &first, &branch), pack(&clone, &other)].concat();
        let push = hold.ask(Method::POST, "/git-receive-pack").body(body);
        let answer = push.send().await.unwrap();
        let status = answer.status();
        let said = answer.text().await.unwrap();
        let ng = said.contains(&format!("ng refs/heads/{branch}"));
        refused.push((status, ng, holding(&area.bare(), "") == kept));
    }
    assert_eq!(refused, [(StatusCode::OK, true, true); 2]);
    assert_eq!(tip(&area.bare(), &branch), Some(first.clone()));

    // Git compresses a fetch request over a kibibyte, which one that asks for this many commits always is.
    git(&clone, &["reset", "-q", "--hard", &first]);
    git(&clone, &["commit", "-q", "--allow-empty", "-m", "Last"]);
    let work = area.forge.0.join("seed");
    for n in 0..64 {
        let n = n.to_string();
        git(&work, &["commit", "-q", "--allow-empty", "-m", &n]);
        git(&work, &["branch", &format!("later-{n}")]);
    }
    git(
        &work,
        &["push", "-q", "--all", area.bare().to_str().unwrap()],
    );
    let zipped = || {
        let trace = fs::read_to_string(clone.join(TRACE)).unwrap();
        trace.to_lowercase().contains("content-encoding: gzip")
    };
    assert!(!zipped());
    let (fetched, said) = hold.git(&clone, &["fetch", "origin"]);
    assert!(fetched, "{said}");
    assert!(zipped(), "the fetch request was not compressed");
    let main = git(&clone, &["rev-parse", "origin/main"]);
    assert_eq!(Some(main), tip(&area.bare(), "main"));
    let last = git(&clone, &["rev-parse", "HEAD"]);
    let (pushed, said) = hold.git(&clone, &["push", "origin", &own]);
    assert!(pushed, "{said}");
    assert_eq!(tip(&area.bare(), &branch), Some(last));
}

#[tokio::test]
async fn a_claim_that_does_not_hold_the_run_reaches_nothing_and_a_push_it_began_moves_nothing() {
    let area = Area::new("area_stale").await;
    let h = &area.h;
    let (_, token) = h.join("box").await;
    let (_, other_token) = h.join("other").await;
    let (task, run) = area.queue(AREA, SCRIPT).await;
    let taken = Taken::of(&area, &token).await;
    taken.start().await;
    let hold = &taken.hold;
    assert_eq!(hold.statuses().await[0], StatusCode::OK);
    let (_, _) = area.queue(AREA, SCRIPT).await;
    let other = Taken::of(&area, &other_token).await;
    other.start().await;
    let (_, _) = area.queue(AREA, SCRIPT).await;
    let second = Taken::of(&area, &token).await;
    second.start().await;

    let with = |token: &str, claim: &str| Hold {
        token: token.to_owned(),
        claim: claim.to_owned(),
        ..hold.clone()
    };
    let others = [
        ("another node", with(&other_token, &hold.claim)),
        ("another run's claim", with(&other_token, &other.hold.claim)),
        (
            "the claim of the node's own other run",
            with(&token, &second.hold.claim),
        ),
        (
            "an unknown claim",
            with(&token, &Uuid::new_v4().to_string()),
        ),
        ("no claim", with(&token, "")),
    ];
    for (who, hold) in &others {
        assert_eq!(hold.statuses().await, STALE, "{who}");
    }
    let unknown = with("no-such-token", &hold.claim).statuses().await;
    assert_eq!(unknown, [StatusCode::UNAUTHORIZED; 4]);

    let lease = async |sql: &str| {
        let sql = format!("UPDATE goals.runs SET lease_until = now() {sql} WHERE run_id = $1");
        h.shared(async |tx| Ok(tx.execute(&sql, &[&run.0]).await?))
            .await;
    };
    lease("- interval '1 second'").await;
    let served = [StatusCode::OK; 4];
    assert_eq!(hold.statuses().await, served, "an expired lease");
    for (who, hold) in &others {
        assert_eq!(hold.statuses().await, STALE, "{who}, an expired lease");
    }
    lease("+ interval '1 hour'").await;

    // A push that began under the claim and whose last bytes come after the run ended.
    let dir = h.dir("client");
    fs::create_dir_all(&dir).unwrap();
    git(
        &dir,
        &["clone", "-q", area.bare().to_str().unwrap(), "clone"],
    );
    let clone = dir.join("clone");
    git(&clone, &["commit", "-q", "--allow-empty", "-m", "Late"]);
    let head = git(&clone, &["rev-parse", "HEAD"]);
    let branch = format!("lina/{}", task.0);
    let push = Slow::begin(hold, moving(UNBORN, &head, &branch)).await;
    eventually("the push never began", async || {
        (area.staged() == 1).then_some(())
    })
    .await;
    let before = refs(&area.bare());
    assert!(h.shared(async |tx| goals::run_cancel(tx, run).await).await);
    push.send.send(pack(&clone, &head)).await.unwrap();
    let Slow { send, answer } = push;
    drop(send);
    assert_eq!(
        answer.await.unwrap().unwrap().status(),
        StatusCode::CONFLICT
    );
    assert_eq!(refs(&area.bare()), before);
    assert_eq!(hold.statuses().await, STALE, "an ended run");
}

/// A lease that ran out does not lose a run: its claim stands until the run ends or is given to a node again.
#[tokio::test]
async fn a_run_past_its_lease_clones_and_pushes_its_own_branch_until_another_run_takes_its_place() {
    let area = Area::new("area_lapsed").await;
    let h = &area.h;
    let (_, token) = h.join("box").await;
    let (task, run) = area.queue(AREA, SCRIPT).await;
    let taken = Taken::of(&area, &token).await;
    let hold = &taken.hold;
    let lease = async |run: Uuid, sql: &str| {
        let sql = format!("UPDATE goals.runs SET lease_until = now() {sql} WHERE run_id = $1");
        let set = h.shared(async |tx| Ok(tx.execute(&sql, &[&run]).await?));
        assert_eq!(set.await, 1);
    };
    let (over, live) = ("- interval '1 second'", "+ interval '1 hour'");

    // A node clones before it starts the run.
    lease(run.0, over).await;
    let dir = h.dir("client");
    fs::create_dir_all(&dir).unwrap();
    let (cloned, said) = hold.git(&dir, &["clone", "-q", &hold.url, "clone"]);
    assert!(cloned, "{said}");
    let clone = dir.join("clone");
    let commit = |name: &str| {
        git(&clone, &["commit", "-q", "--allow-empty", "-m", name]);
        git(&clone, &["rev-parse", "HEAD"])
    };
    let first = commit("First");
    let branch = format!("lina/{}", task.0);
    let own = format!("HEAD:refs/heads/{branch}");
    let before = refs(&area.bare());
    let (pushed, said) = hold.git(&clone, &["push", "origin", &own]);
    assert!(!pushed && said.contains("409"), "not started: {said}");

    lease(run.0, live).await;
    taken.start().await;
    lease(run.0, over).await;
    let (pushed, said) = hold.git(&clone, &["push", "origin", "HEAD:refs/heads/main"]);
    assert!(!pushed && said.contains("403"), "{said}");
    assert_eq!(refs(&area.bare()), before);
    let (pushed, said) = hold.git(&clone, &["push", "origin", &own]);
    assert!(pushed, "{said}");
    assert_eq!(tip(&area.bare(), &branch), Some(first.clone()));

    // Another run takes its place while a push of it still comes in.
    let late = commit("Late");
    let push = Slow::begin(hold, moving(&first, &late, &branch)).await;
    eventually("the push never began", async || {
        (area.staged() == 1).then_some(())
    })
    .await;
    let replaced = h.shared(async |tx| goals::run_cancel_silent(tx, run, Duration::ZERO).await);
    assert!(replaced.await);
    let (_, other_token) = h.join("other").await;
    let next = Taken::of(&area, &other_token).await;
    assert_eq!(next.prepare["task"], json!(task.0));
    next.start().await;
    let before = refs(&area.bare());
    let Slow { send, answer } = push;
    // The core may have refused the push already, and then takes no more of it.
    let _ = send.send(pack(&clone, &late)).await;
    drop(send);
    assert_eq!(
        answer.await.unwrap().unwrap().status(),
        StatusCode::CONFLICT
    );
    assert_eq!(refs(&area.bare()), before);
    assert_eq!(hold.statuses().await, STALE, "a run that was replaced");

    // The run in its place holds the branch, also past its lease, until it is stopped.
    let run = next.prepare["run"].as_str().unwrap().parse().unwrap();
    lease(run, over).await;
    let (pushed, said) = next.hold.git(&clone, &["push", &next.hold.url, &own]);
    assert!(pushed, "{said}");
    assert_eq!(tip(&area.bare(), &branch), Some(late));
    let stopped = h.shared(async |tx| goals::run_cancel(tx, RunId(run)).await);
    assert!(stopped.await);
    assert_eq!(next.hold.statuses().await, STALE, "a stopped run");
}

/// A started run, a clone of its repository with two commits of its own, and the run's branch.
struct Pushes {
    area: Area,
    run: RunId,
    hold: Hold,
    branch: String,
    clone: PathBuf,
    one: String,
    two: String,
}

impl Pushes {
    async fn new(name: &str) -> Self {
        let area = Area::new(name).await;
        let (_, token) = area.h.join("box").await;
        let (task, run) = area.queue(AREA, SCRIPT).await;
        let taken = Taken::of(&area, &token).await;
        taken.start().await;
        // No node asks for the run again, and some tests take longer than its lease.
        let lease =
            "UPDATE goals.runs SET lease_until = now() + interval '1 hour' WHERE run_id = $1";
        area.h
            .shared(async |tx| Ok(tx.execute(lease, &[&run.0]).await?))
            .await;
        let hold = taken.hold;
        let dir = area.h.dir("client");
        fs::create_dir_all(&dir).unwrap();
        let (cloned, said) = hold.git(&dir, &["clone", "-q", &hold.url, "clone"]);
        assert!(cloned, "{said}");
        let clone = dir.join("clone");
        let [one, two] = ["One", "Two"].map(|name| {
            git(&clone, &["commit", "-q", "--allow-empty", "-m", name]);
            git(&clone, &["rev-parse", "HEAD"])
        });
        Self {
            area,
            run,
            hold,
            branch: format!("lina/{}", task.0),
            clone,
            one,
            two,
        }
    }

    /// The first commit's push, once the core keeps the part of it that came.
    async fn begun(&self) -> Slow {
        let push = Slow::begin(&self.hold, moving(UNBORN, &self.one, &self.branch)).await;
        eventually("the push never began", async || {
            (self.area.staged() == 1).then_some(())
        })
        .await;
        push
    }

    /// Pushes what the clone is at with git, and says whether it went through and what git said.
    async fn push(&self) -> (bool, String) {
        let (hold, clone) = (self.hold.clone(), self.clone.clone());
        let own = format!("HEAD:refs/heads/{}", self.branch);
        let push = tokio::task::spawn_blocking(move || hold.git(&clone, &["push", "origin", &own]));
        push.await.unwrap()
    }

    /// Holds git in the hook it runs at `state` of moving a branch, for as long as the file this gives stands.
    fn held_at(&self, state: &str) -> PathBuf {
        let wait = self.area.forge.0.join("wait");
        fs::write(&wait, "").unwrap();
        let hooks = self.area.bare().join("hooks");
        fs::create_dir_all(&hooks).unwrap();
        let at = wait.display();
        let hook = format!(
            "#!/bin/sh\n[ \"$1\" != {state} ] || while [ -e '{at}' ]; do sleep 0.05; done\n"
        );
        lina_node::install(&hooks, "reference-transaction", &hook);
        wait
    }
}

#[tokio::test]
async fn a_push_that_may_not_be_made_is_refused_before_its_pack_is_kept() {
    let p = Pushes::new("area_judged").await;
    let mut main = Slow::begin(&p.hold, moving(UNBORN, &p.one, "main")).await;
    assert_eq!(main.answered().await, StatusCode::FORBIDDEN);
    assert_eq!(p.area.staged(), 0);
}

#[tokio::test]
async fn a_run_s_second_push_is_read_after_its_first() {
    let p = Pushes::new("area_turn").await;
    let first = p.begun().await;
    // It stands on the first, so git takes it only after that one.
    let whole = [moving(&p.one, &p.two, &p.branch), pack(&p.clone, &p.two)].concat();
    let second = p.hold.ask(Method::POST, "/git-receive-pack").body(whole);
    let h = &p.area.h;
    // Until `count` of the core's queries like `sql` wait for what `tx` holds.
    let waiting = async |tx: &Transaction<'_>, count: i64, sql: &str| {
        let holder = tx.query_one("SELECT pg_backend_pid()", &[]).await.unwrap();
        let holder: i32 = holder.get(0);
        eventually("the pushes never asked for their run", async || {
            let count_sql = "SELECT count(*) FROM pg_stat_activity
                WHERE $1 = ANY(pg_blocking_pids(pid)) AND query LIKE $2";
            let found = h.shared(async |tx| Ok(tx.query_one(count_sql, &[&holder, &sql]).await?));
            (found.await.get::<_, i64>(0) == count).then_some(())
        })
        .await;
    };
    // The second push has come when it asks whether it may be made.
    let second = h
        .shared(async |tx| {
            let run = "SELECT FROM goals.runs WHERE run_id = $1 FOR UPDATE";
            tx.execute(run, &[&p.run.0]).await?;
            let second = tokio::spawn(second.send());
            waiting(
                tx,
                1,
                "SELECT coalesce(lease_until%FROM goals.runs%FOR UPDATE",
            )
            .await;
            Ok(second)
        })
        .await;
    // Neither is read to its end while both ask again whether their claim holds the run, and only one is kept.
    h.shared(async |tx| {
        tx.execute("LOCK TABLE goals.runs", &[]).await?;
        waiting(
            tx,
            2,
            "SELECT t.repo, t.task_id, r.branch_n FROM goals.runs%",
        )
        .await;
        assert_eq!(
            p.area.staged(),
            1,
            "the second push was read beside the first"
        );
        Ok(())
    })
    .await;

    let Slow { send, answer } = first;
    send.send(pack(&p.clone, &p.one)).await.unwrap();
    drop(send);
    for answer in [answer, second] {
        let answer = answer.await.unwrap().unwrap();
        assert_eq!(answer.status(), StatusCode::OK);
        let said = answer.text().await.unwrap();
        assert!(
            said.contains(&format!("ok refs/heads/{}", p.branch)),
            "{said}"
        );
    }
    assert_eq!(tip(&p.area.bare(), &p.branch), Some(p.two));
}

#[tokio::test]
async fn a_push_that_stands_open_ends_with_its_run() {
    let p = Pushes::new("area_open").await;
    let mut open = p.begun().await;
    let cancelled = p
        .area
        .h
        .shared(async |tx| goals::run_cancel(tx, p.run).await);
    assert!(cancelled.await);
    assert_eq!(open.answered().await, StatusCode::CONFLICT);
    assert_eq!(p.area.staged(), 0);
}

#[tokio::test]
async fn a_run_that_ends_while_git_takes_its_push_moves_nothing_and_leaves_nothing() {
    let Pushes {
        area,
        run,
        hold,
        branch,
        clone,
        ..
    } = Pushes::new("area_race").await;
    let (before, kept) = (refs(&area.bare()), holding(&area.bare(), ""));

    let bin = area.forge.0.join("bin");
    fs::write(bin.join("hold"), "").unwrap();
    let own = format!("HEAD:refs/heads/{branch}");
    let push = tokio::task::spawn_blocking(move || hold.git(&clone, &["push", "origin", &own]));
    eventually("git never took the push", async || {
        bin.join("inside").exists().then_some(())
    })
    .await;
    assert!(
        area.h
            .shared(async |tx| goals::run_cancel(tx, run).await)
            .await
    );
    fs::remove_file(bin.join("hold")).unwrap();
    let (pushed, said) = push.await.unwrap();
    assert!(!pushed && said.contains("409"), "{said}");
    assert_eq!(refs(&area.bare()), before);
    assert_eq!(holding(&area.bare(), ""), kept);
}

#[tokio::test]
async fn a_push_whose_branch_git_does_not_move_in_time_fails_and_goes_through_when_made_again() {
    let p = Pushes::new("area_stuck").await;
    let stuck = p.area.forge.0.join("bin/stuck");
    fs::write(&stuck, "").unwrap();
    let (pushed, said) = p.push().await;
    assert!(!pushed && said.contains("502"), "{said}");
    assert_eq!(tip(&p.area.bare(), &p.branch), None);

    fs::remove_file(&stuck).unwrap();
    let (pushed, said) = p.push().await;
    assert!(pushed, "{said}");
    assert_eq!(tip(&p.area.bare(), &p.branch), Some(p.two.clone()));
}

#[tokio::test]
async fn a_git_stopped_while_it_holds_the_branch_s_lock_leaves_none() {
    let p = Pushes::new("area_locked").await;
    let lock = p.area.bare().join(format!("refs/heads/{}.lock", p.branch));
    let wait = p.held_at("prepared");
    let locked = eventually("git never locked the branch", async || {
        lock.exists().then_some(())
    });
    let ((pushed, said), ()) = tokio::join!(p.push(), locked);
    assert!(!pushed && said.contains("502"), "{said}");
    assert!(!lock.exists(), "the branch stayed locked");
    assert_eq!(tip(&p.area.bare(), &p.branch), None);

    fs::remove_file(&wait).unwrap();
    let (pushed, said) = p.push().await;
    assert!(pushed, "{said}");
    assert_eq!(tip(&p.area.bare(), &p.branch), Some(p.two.clone()));
}

#[tokio::test]
async fn a_git_stopped_after_it_moved_the_branch_has_taken_the_push() {
    let p = Pushes::new("area_moved").await;
    p.held_at("committed");
    let (pushed, said) = p.push().await;
    assert_eq!(tip(&p.area.bare(), &p.branch), Some(p.two.clone()));
    assert!(pushed, "{said}");
}

/// A run that waits at a usage limit resumes on the build it started on, also after the core was upgraded.
#[tokio::test]
async fn a_waiting_run_keeps_the_way_to_its_repository_when_the_core_is_upgraded() {
    let before = releases::previous();
    let area = Area::new("area_upgrade").await;
    let h = &area.h;
    let (_, token) = h.join("box").await;
    let address = format!("file://{}", area.bare().display());
    for (n, (repo, knows)) in [
        (AREA, true),
        (address.as_str(), true),
        (AREA, false),
        (address.as_str(), false),
    ]
    .into_iter()
    .enumerate()
    {
        let (task, run) = area.queue(repo, SCRIPT).await;
        let first = Taken::by(&area, &token, lina_core::VERSION, knows).await;
        first.start().await;
        let claim = goals::Claim(first.hold.claim.parse().unwrap());
        let waits = h
            .shared(async |tx| {
                let until = std::time::SystemTime::now();
                goals::run_waits(tx, run, claim, until, goals::Wait::Limit).await
            })
            .await;
        assert!(waits);
        // As if the release before the core's had started it.
        let sql = "UPDATE goals.runs SET not_before = now(), limit_until = NULL,
            started_runtime = started_runtime || jsonb_build_object('node', $2::text) WHERE run_id = $1";
        h.shared(async |tx| Ok(tx.execute(sql, &[&run.0, &before]).await?))
            .await;

        let resumed = Taken::by(&area, &token, &before, knows).await;
        let p = &resumed.prepare;
        assert_eq!(p["run"], json!(run.0));
        assert_eq!(p["repo_from_core"], knows, "{repo}");
        assert_eq!(p["repo"], if knows { AREA } else { repo });
        resumed.start_on(&before).await;
        if knows {
            let hold = &resumed.hold;
            let dir = h.dir(&format!("client-{n}"));
            fs::create_dir_all(&dir).unwrap();
            let (cloned, said) = hold.git(&dir, &["clone", "-q", &hold.url, "clone"]);
            assert!(cloned, "{said}");
            let clone = dir.join("clone");
            git(&clone, &["commit", "-q", "--allow-empty", "-m", "Resumed"]);
            let branch = format!("lina/{}", task.0);
            let own = format!("HEAD:refs/heads/{branch}");
            let (pushed, said) = hold.git(&clone, &["push", "origin", &own]);
            assert!(pushed, "{said}");
            let head = git(&clone, &["rev-parse", "HEAD"]);
            assert_eq!(tip(&area.bare(), &branch), Some(head));
        }
        h.shared(async |tx| goals::run_cancel(tx, run).await).await;
    }
}

/// A node reports the builds it keeps warm under the area's name, the only one it knows the repository by.
#[tokio::test]
async fn a_build_kept_warm_for_an_area_draws_the_task_that_names_the_area_s_address() {
    let area = Area::new("area_warm").await;
    let warm = area.h.scripted(&area.h.join("warm").await.1);
    let cold = area.h.scripted(&area.h.join("cold").await.1);
    let mut small = live::capacity(8192);
    let mut large = live::capacity(32000);
    for poll in [&mut small, &mut large] {
        poll["accepts_core_repository"] = json!(true);
    }
    small["live"]["warm"] = json!([{"repo": AREA, "base": "main", "commit": "a".repeat(40)}]);
    large["live"]["warm"] = json!([{"repo": AREA, "base": "other", "commit": "b".repeat(40)}]);
    assert!(Taken::post(&warm, &small).await["prepare"].is_null());
    let address = format!("file://{}", area.bare().display());
    let (_, run) = area.queue(&address, SCRIPT).await;
    assert!(Taken::post(&cold, &large).await["prepare"].is_null());
    let prepare = Taken::post(&warm, &small).await["prepare"].take();
    assert_eq!(prepare["run"], json!(run.0));
    assert_eq!(prepare["repo"], AREA);
}

#[tokio::test]
async fn a_task_s_repository_that_is_no_area_s_or_leads_out_of_the_forge_is_not_served() {
    let area = Area::new("area_names").await;
    let (_, token) = area.h.join("box").await;
    let outside = format!("file://{}/private.git", area.forge.0.display());
    for (repo, remembered) in [
        ("../private", true),
        ("x%2F..%2F..%2Fprivate", true),
        ("unlisted", false),
        (outside.as_str(), false),
    ] {
        if remembered {
            area.remember(repo).await;
        }
        let (_, run) = area.queue(repo, SCRIPT).await;
        let taken = Taken::of(&area, &token).await;
        assert_eq!(taken.prepare["repo"], repo);
        assert_eq!(taken.prepare["repo_from_core"], false, "{repo}");
        taken.start().await;
        let [read, fetch, write, push] = taken.hold.statuses().await;
        assert_eq!(
            [read, fetch, write, push],
            [StatusCode::NOT_FOUND; 4],
            "{repo}"
        );
        area.h
            .shared(async |tx| goals::run_cancel(tx, run).await)
            .await;
    }

    let (_, _) = area.queue(AREA, SCRIPT).await;
    let taken = Taken::of(&area, &token).await;
    for path in [
        "/%2e%2e%2funlisted/info/refs?service=git-upload-pack",
        "/..%2f..%2fprivate/info/refs?service=git-upload-pack",
        "/HEAD",
        "/objects/info/packs",
    ] {
        let answer = taken.hold.ask(Method::GET, path).send().await.unwrap();
        assert_eq!(answer.status(), StatusCode::NOT_FOUND, "{path}");
    }
}
