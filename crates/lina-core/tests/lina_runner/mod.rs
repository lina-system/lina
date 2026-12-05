//! A work machine for the tests: the real `lina-runner` in a folder of its own, a stand-in coding tool first on its
//! PATH, and a local bare repository as a task's repo. Git gets its identity from the environment, never from the
//! machine's git config.

use std::env;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{self, Child, Command};
use std::sync::Arc;

use axum::Router;
use axum::body::Bytes;
use axum::extract::State;
use axum::http::header::{AUTHORIZATION, CONTENT_TYPE};
use axum::http::{HeaderMap, StatusCode, Uri};
use tokio::net::TcpListener;
use tokio::sync::watch;

use crate::server::Core;

/// Git's identity and an empty config, for the test's own git and for the runner, its git and the stand-in.
const GIT: [(&str, &str); 6] = [
    ("GIT_AUTHOR_NAME", "Stand-in"),
    ("GIT_AUTHOR_EMAIL", "stand-in@example.invalid"),
    ("GIT_COMMITTER_NAME", "Stand-in"),
    ("GIT_COMMITTER_EMAIL", "stand-in@example.invalid"),
    ("GIT_CONFIG_GLOBAL", "/dev/null"),
    ("GIT_CONFIG_NOSYSTEM", "1"),
];

/// The stand-in coding tool, installed as `claude`: it prints its arguments, so log.txt shows them, then runs its
/// brief, which comes on standard input, as a shell script. The rules the core adds after the brief are prose, so the
/// script stops before them. A user-level instruction file at `$HOME/.claude/CLAUDE.md` is obeyed, by writing its text
/// into `RESULT.md` after the brief, unless the start carries `--safe-mode`. Every sleep a test writes in a brief is
/// 20 seconds at most.
///
/// With `--input-format` it takes messages while it runs, as claude does. The brief is the content of the first JSON
/// line on standard input, and the content of each later one is added to `../notes.txt` as a line, as it comes. Once
/// the script ended it writes a result event with the last line the script printed, or `done`, and exits with the
/// script's status after its input is closed.
pub const STAND_IN: &str = r#"#!/bin/sh
echo "args: $*"
events=
case " $* " in
  *" --input-format "*)
    events=1
    IFS= read -r first
    brief=$(printf '%s\n' "$first" |
      perl -MJSON::PP -e 'binmode STDOUT, ":utf8"; print decode_json(scalar <STDIN>)->{message}{content}')
    ;;
  *) brief=$(cat) ;;
esac
marker=
case " $* " in
  *" --safe-mode "*) ;;
  *)
    if [ -n "$brief" ] && [ -f "$HOME/.claude/CLAUDE.md" ]; then
      marker=$(cat "$HOME/.claude/CLAUDE.md")
    fi
    ;;
esac
script=${brief%%Rules of this run:*}
if [ -n "$events" ]; then
  # A command in the background gets no input unless it is named.
  exec 3<&0
  perl -MJSON::PP -e '
    while (my $line = <STDIN>) {
      (my $words = decode_json($line)->{message}{content}) =~ s/\n/ /g;
      open my $notes, ">>:utf8", "../notes.txt" or die;
      print $notes "$words\n";
    }' <&3 &
  reader=$!
  # The script runs in a subshell, so its $$ is still the tool that leads the group. What it prints goes through a file
  # beside the stand-in, which a process left running holds without holding up the end.
  said=$0.said.$$
  : > "$said"
  exec 4< "$said"
  perl -MJSON::PP -e '
    my ($said, $ended) = ("");
    until ($ended) {
      $ended = !-e $ARGV[0];
      while (sysread STDIN, my $chunk, 65536) { syswrite STDOUT, $chunk; $said .= $chunk }
      select undef, undef, undef, 0.05 unless $ended;
    }
    syswrite STDOUT, "\n" if $said =~ /[^\n]\z/;
    my $last = (grep { /\S/ } split /\n/, $said)[-1] // "done";
    utf8::decode($last);
    syswrite STDOUT, encode_json({type => "result", subtype => "success", result => $last}) . "\n";
  ' "$said" <&4 3<&- 4<&- &
  relay=$!
  (set -e; eval "$script") < /dev/null >> "$said" 2>&1 3<&- 4<&-
  status=$?
  rm "$said"
  wait "$relay"
  [ -z "$marker" ] || printf '%s\n' "$marker" >> RESULT.md
  # The reader ends when the input is closed.
  wait "$reader"
  exit $status
fi
if [ -z "$marker" ]; then
  exec /bin/sh -ec "$script"
fi
/bin/sh -ec "$script"
status=$?
printf '%s\n' "$marker" >> RESULT.md
exit $status
"#;

/// A folder of the test's own under the target's tmp, removed when dropped.
pub struct Scratch(pub PathBuf);

impl Scratch {
    pub fn new(name: &str) -> Self {
        let path =
            Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!("runner-{name}-{}", process::id()));
        let _ = fs::remove_dir_all(&path);
        fs::create_dir_all(&path).unwrap();
        Self(path)
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

/// What git printed, trimmed; panics when it fails.
pub fn git(dir: &Path, args: &[&str]) -> String {
    let output = Command::new("git")
        .args(args)
        .current_dir(dir)
        .envs(GIT)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "git {args:?} failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout).unwrap().trim().to_owned()
}

/// The commit a branch of the repository points at, if it has the branch.
pub fn tip(repo: &Path, branch: &str) -> Option<String> {
    let output = Command::new("git")
        .args([
            "rev-parse",
            "--verify",
            "--quiet",
            &format!("refs/heads/{branch}"),
        ])
        .current_dir(repo)
        .envs(GIT)
        .output()
        .unwrap();
    output
        .status
        .success()
        .then(|| String::from_utf8(output.stdout).unwrap().trim().to_owned())
}

/// A bare repository whose default branch `main` has one commit, and whose branch `feature` has one more.
pub fn origin(scratch: &Path) -> PathBuf {
    let seed = scratch.join("seed");
    fs::create_dir_all(&seed).unwrap();
    git(&seed, &["init", "-q", "-b", "main"]);
    fs::write(seed.join("README.md"), "seed\n").unwrap();
    git(&seed, &["add", "README.md"]);
    git(&seed, &["commit", "-qm", "seed"]);
    git(&seed, &["checkout", "-qb", "feature"]);
    fs::write(seed.join("feature.txt"), "feature\n").unwrap();
    git(&seed, &["add", "feature.txt"]);
    git(&seed, &["commit", "-qm", "feature"]);
    git(&seed, &["checkout", "-q", "main"]);
    let origin = scratch.join("origin.git");
    git(
        scratch,
        &["clone", "-q", "--bare", "seed", origin.to_str().unwrap()],
    );
    origin
}

/// A bin folder holding the stand-in under the name `claude`.
pub fn stand_in(scratch: &Path) -> PathBuf {
    let bin = scratch.join("bin");
    fs::create_dir_all(&bin).unwrap();
    install(&bin, "claude", STAND_IN);
    bin
}

/// Writes an executable script into the bin folder under a tool's name, replacing the one there.
pub fn install(bin: &Path, name: &str, script: &str) {
    let tool = bin.join(name);
    fs::write(&tool, script).unwrap();
    fs::set_permissions(&tool, fs::Permissions::from_mode(0o755)).unwrap();
}

/// The address the core listens on, without a path.
pub fn base(core: &Core) -> &str {
    core.agents.strip_suffix("/api/lina/agents").unwrap()
}

/// A network between a runner and the core that is slow for end reports only: a poll passes at once, and an end report
/// waits until the gate is opened.
pub struct Gate {
    pub base: String,
    passage: Arc<Passage>,
}

struct Passage {
    core: String,
    client: reqwest::Client,
    open: watch::Sender<bool>,
    waiting: watch::Sender<bool>,
}

impl Gate {
    pub async fn start(core: &Core) -> Self {
        let passage = Arc::new(Passage {
            core: base(core).to_owned(),
            client: reqwest::Client::new(),
            open: watch::Sender::new(false),
            waiting: watch::Sender::new(false),
        });
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let router = Router::new()
            .fallback(pass)
            .with_state(Arc::clone(&passage));
        tokio::spawn(async move { axum::serve(listener, router).await });
        Self { base, passage }
    }

    /// Returns once an end report waits at the gate.
    pub async fn waiting(&self) {
        let mut waiting = self.passage.waiting.subscribe();
        waiting.wait_for(|waiting| *waiting).await.unwrap();
    }

    pub fn open(&self) {
        self.passage.open.send_replace(true);
    }
}

async fn pass(
    State(passage): State<Arc<Passage>>,
    uri: Uri,
    headers: HeaderMap,
    body: Bytes,
) -> (StatusCode, Bytes) {
    if uri.path().ends_with("/end") {
        passage.waiting.send_replace(true);
        let mut open = passage.open.subscribe();
        open.wait_for(|open| *open).await.unwrap();
    }
    let response = passage
        .client
        .post(format!("{}{}", passage.core, uri.path()))
        .header(AUTHORIZATION, &headers[AUTHORIZATION])
        .header(CONTENT_TYPE, "application/json")
        .body(body)
        .send()
        .await
        .unwrap();
    (response.status(), response.bytes().await.unwrap())
}

/// The HOME of the runner of this machine folder: a folder beside it.
pub fn home(folder: &Path) -> PathBuf {
    folder.with_extension("home")
}

/// `lina-runner run` on one machine's folder, killed when dropped.
pub struct Runner {
    child: Child,
}

impl Runner {
    /// A runner that reaches the core directly.
    pub fn start(
        folder: &Path,
        core: &Core,
        token: &str,
        room: u32,
        bin: &Path,
        flags: &[&str],
    ) -> Self {
        Self::start_at(folder, base(core), token, room, bin, flags)
    }

    /// Writes the folder's state.json and starts the runner against the core at `base`, with `bin` and the system's
    /// folders as its PATH, the folder's [`home`] as its HOME, and these flags.
    pub fn start_at(
        folder: &Path,
        base: &str,
        token: &str,
        room: u32,
        bin: &Path,
        flags: &[&str],
    ) -> Self {
        let state = serde_json::json!({"core": base, "token": token, "room": room});
        Self::start_with(folder, &state, bin, flags)
    }

    /// A runner of a machine joined with `--unconfined`.
    pub fn start_unconfined(folder: &Path, core: &Core, token: &str, bin: &Path) -> Self {
        let state =
            serde_json::json!({"core": base(core), "token": token, "room": 1, "unconfined": true});
        Self::start_with(folder, &state, bin, &[])
    }

    fn start_with(folder: &Path, state: &serde_json::Value, bin: &Path, flags: &[&str]) -> Self {
        fs::create_dir_all(folder).unwrap();
        fs::write(folder.join("state.json"), state.to_string()).unwrap();
        // No folder of the test machine's own: the runner proves every coding tool it finds, and must find only the
        // stand-ins.
        let path = env::join_paths([bin, Path::new("/usr/bin"), Path::new("/bin")]).unwrap();
        // A HOME of the test's own, which a test can scan for what a run wrote outside its task folder.
        let home = home(folder);
        fs::create_dir_all(&home).unwrap();
        let child = Command::new(env!("CARGO_BIN_EXE_lina-runner"))
            .arg("run")
            .arg(folder)
            .args(flags)
            .env("PATH", path)
            .env("HOME", home)
            .envs(GIT)
            .spawn()
            .unwrap();
        Self { child }
    }
}

impl Drop for Runner {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}
