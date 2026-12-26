//! Test harness for `lina-node`: isolated folder, stand-in coding tool, bare git origin, and end-report gate.

use std::env;
use std::fs;
use std::io::{BufRead, BufReader};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{self, Child, Command, Stdio};
use std::sync::Arc;

use axum::Router;
use axum::body::Bytes;
use axum::extract::State;
use axum::http::{HeaderMap, Method, StatusCode, Uri};
use tokio::net::TcpListener;
use tokio::sync::watch;

use crate::server::Core;

const GIT: [(&str, &str); 6] = [
    ("GIT_AUTHOR_NAME", "Stand-in"),
    ("GIT_AUTHOR_EMAIL", "stand-in@example.invalid"),
    ("GIT_COMMITTER_NAME", "Stand-in"),
    ("GIT_COMMITTER_EMAIL", "stand-in@example.invalid"),
    ("GIT_CONFIG_GLOBAL", "/dev/null"),
    ("GIT_CONFIG_NOSYSTEM", "1"),
];

pub const STAND_IN: &str = r#"#!/bin/sh
echo "args: $*"
events=
# The text of one stream-json message, without a Perl module: a slim container image has no JSON::PP.
words='sub words {
  my ($text) = $_[0] =~ /"content":"((?:[^"\\]++|\\.)*+)"/ or die "no content: $_[0]";
  my %named = (n => "\n", t => "\t", r => "\r", b => "\b", f => "\f");
  $text =~ s{\\(?:u(.{4})|(.))}{defined $1 ? chr hex $1 : $named{$2} // $2}ge;
  $text
}'
case " $* " in
  *" --input-format "*)
    events=1
    IFS= read -r first
    brief=$(printf '%s\n' "$first" | perl -e "$words"' print words(scalar <STDIN>)') || exit 1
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
nl='
'
script=${brief#*"$nl$nl"}
script=${script%%Rules of this run:*}
if [ -n "$events" ]; then
  exec 3<&0
  perl -e "$words"'
    while (my $line = <STDIN>) {
      (my $said = words($line)) =~ s/\n/ /g;
      open my $notes, ">>", "../notes.txt" or die;
      print $notes "$said\n";
    }' <&3 &
  reader=$!
  # Not beside the tool: a container mounts that file alone, in a folder its user cannot write.
  said=$TMPDIR/stand-in.said.$$
  : > "$said"
  exec 4< "$said" 5>> "$said"
  # What the script says can hold a secret, so it has no name a killed run could leave behind. The empty file that takes
  # the name tells the relay, by going away, that the script has ended.
  rm "$said"
  : > "$said"
  perl -e '
    my ($said, $ended) = ("");
    until ($ended) {
      $ended = !-e $ARGV[0];
      while (sysread STDIN, my $chunk, 65536) { syswrite STDOUT, $chunk; $said .= $chunk }
      select undef, undef, undef, 0.05 unless $ended;
    }
    syswrite STDOUT, "\n" if $said =~ /[^\n]\z/;
    my $last = (grep { /\S/ } split /\n/, $said)[-1] // "done";
    # Bytes that are no UTF-8 become Latin-1 characters, so the line is always valid.
    utf8::decode($last);
    utf8::encode($last);
    $last =~ s/(["\\])/\\$1/g;
    $last =~ s/([\x00-\x1f])/sprintf "\\u%04x", ord $1/ge;
    syswrite STDOUT, qq({"type":"result","subtype":"success","result":"$last"}\n);
  ' "$said" <&4 3<&- 4<&- 5>&- &
  relay=$!
  (set -e; eval "$script") < /dev/null >&5 2>&1 3<&- 4<&- 5>&-
  status=$?
  rm "$said"
  wait "$relay"
  [ -z "$marker" ] || printf '%s\n' "$marker" >> RESULT.md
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

pub struct Scratch(pub PathBuf);

/// Where the node suite keeps its folders. A run held by `lina-node` may write to the temp folders (`$TMPDIR` and
/// `/tmp`), so a node folder or home there would make "outside its folders" a path the run may write. When cargo's
/// target folder lies in one (`CARGO_TARGET_DIR=/tmp/...`), the folders go to `/var/tmp` instead.
fn scratch_root() -> PathBuf {
    let target = Path::new(env!("CARGO_TARGET_TMPDIR"));
    let in_temp = target.canonicalize().is_ok_and(|real| {
        [env::temp_dir(), PathBuf::from("/tmp")]
            .iter()
            .filter_map(|temp| temp.canonicalize().ok())
            .any(|temp| real.starts_with(temp))
    });
    if in_temp {
        PathBuf::from("/var/tmp/lina-node-suite")
    } else {
        target.to_path_buf()
    }
}

impl Scratch {
    pub fn new(name: &str) -> Self {
        let path = scratch_root().join(format!("runner-{name}-{}", process::id()));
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

pub fn git(dir: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .args(args)
        .current_dir(dir)
        .envs(GIT)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "git {args:?} failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8(out.stdout).unwrap().trim().to_owned()
}

pub fn tip(repo: &Path, branch: &str) -> Option<String> {
    let out = Command::new("git")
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
    out.status
        .success()
        .then(|| String::from_utf8(out.stdout).unwrap().trim().to_owned())
}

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

pub fn stand_in(scratch: &Path) -> PathBuf {
    let bin = scratch.join("bin");
    fs::create_dir_all(&bin).unwrap();
    install(&bin, "claude", STAND_IN);
    bin
}

pub fn install(bin: &Path, name: &str, script: &str) {
    let tool = bin.join(name);
    fs::write(&tool, script).unwrap();
    fs::set_permissions(&tool, fs::Permissions::from_mode(0o755)).unwrap();
}

pub fn base(core: &Core) -> &str {
    core.agents.strip_suffix("/api/lina/agents").unwrap()
}

pub struct Gate {
    pub base: String,
    passage: Arc<Passage>,
}

pub enum PollLoss {
    Request,
    Response,
}
struct LostPoll {
    loss: PollLoss,
    release: Option<PathBuf>,
    polls: tokio::sync::mpsc::UnboundedSender<serde_json::Value>,
    answer: Option<tokio::sync::oneshot::Receiver<()>>,
}

struct Passage {
    idle: watch::Sender<()>,
    poll: std::sync::Mutex<Option<LostPoll>>,
    core: String,
    client: reqwest::Client,
    open: watch::Sender<bool>,
    waiting: watch::Sender<bool>,
    pause_after: std::sync::Mutex<Option<(&'static str, tokio::sync::oneshot::Sender<()>)>>,
    reject_end: std::sync::Mutex<Option<tokio::sync::oneshot::Sender<Bytes>>>,
    held_starts: std::sync::Mutex<Option<tokio::sync::mpsc::UnboundedSender<()>>>,
    /// `/push` asks answered 502 before they reach the core, then ones the core answered whose answer is lost.
    lost: std::sync::Mutex<(u32, u32)>,
}

impl Gate {
    pub async fn start(core: &Core) -> Self {
        let passage = Arc::new(Passage {
            idle: watch::Sender::new(()),
            poll: std::sync::Mutex::new(None),
            core: base(core).to_owned(),
            client: lina_core::http_client::new(),
            open: watch::Sender::new(false),
            waiting: watch::Sender::new(false),
            pause_after: std::sync::Mutex::new(None),
            reject_end: std::sync::Mutex::new(None),
            held_starts: std::sync::Mutex::new(None),
            lost: std::sync::Mutex::new((0, 0)),
        });
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let router = Router::new()
            .fallback(pass)
            .with_state(Arc::clone(&passage));
        tokio::spawn(async move { axum::serve(listener, router).await });
        Self { base, passage }
    }

    /// Hold back a release (unblocking its folder) or the first exit receipt until the sender fires.
    pub fn lose_poll(
        &self,
        loss: PollLoss,
        release: Option<PathBuf>,
    ) -> (
        tokio::sync::mpsc::UnboundedReceiver<serde_json::Value>,
        tokio::sync::oneshot::Sender<()>,
    ) {
        let (polls, rx) = tokio::sync::mpsc::unbounded_channel();
        let (tx, answer) = tokio::sync::oneshot::channel();
        *self.passage.poll.lock().unwrap() = Some(LostPoll {
            loss,
            release,
            polls,
            answer: Some(answer),
        });
        (rx, tx)
    }
    pub async fn waiting(&self) {
        self.passage
            .waiting
            .subscribe()
            .wait_for(|w| *w)
            .await
            .unwrap();
    }
    pub fn idle(&self) -> watch::Receiver<()> {
        self.passage.idle.subscribe()
    }
    pub fn lose_reply(&self, suffix: &'static str) -> tokio::sync::oneshot::Receiver<()> {
        let (tx, rx) = tokio::sync::oneshot::channel();
        *self.passage.pause_after.lock().unwrap() = Some((suffix, tx));
        rx
    }
    pub fn reject_next_end(&self) -> tokio::sync::oneshot::Receiver<Bytes> {
        let (tx, rx) = tokio::sync::oneshot::channel();
        *self.passage.reject_end.lock().unwrap() = Some(tx);
        rx
    }
    /// From now on no request to start a prepared run reaches the core, and none is answered.
    pub fn hold_starts(&self) -> tokio::sync::mpsc::UnboundedReceiver<()> {
        let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
        *self.passage.held_starts.lock().unwrap() = Some(tx);
        rx
    }
    pub fn open(&self) {
        self.passage.open.send_replace(true);
    }
    /// The next `before` `/push` asks never reach the core, and the answers to the `after` ones after them are lost.
    pub fn lose_pushes(&self, before: u32, after: u32) {
        *self.passage.lost.lock().unwrap() = (before, after);
    }
}

/// Which of a `/push` ask and its answer the gate loses: 0 none, 1 the ask, 2 the answer.
fn lose(p: &Passage, path: &str) -> u8 {
    let mut lost = p.lost.lock().unwrap();
    match (path.ends_with("/push"), *lost) {
        (true, (b, a)) if b > 0 => {
            *lost = (b - 1, a);
            1
        }
        (true, (0, a)) if a > 0 => {
            *lost = (0, a - 1);
            2
        }
        _ => 0,
    }
}

async fn pass(
    State(p): State<Arc<Passage>>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    body: Bytes,
) -> (StatusCode, HeaderMap, Bytes) {
    if uri.path().ends_with("/end") {
        p.waiting.send_replace(true);
        p.open.subscribe().wait_for(|o| *o).await.unwrap();
        if let Some(tx) = p.reject_end.lock().unwrap().take() {
            tx.send(body).unwrap();
            return (
                StatusCode::UNPROCESSABLE_ENTITY,
                HeaderMap::new(),
                Bytes::new(),
            );
        }
    }
    let held = p.held_starts.lock().unwrap().clone();
    if let Some(held) = held
        && uri.path().ends_with("/poll")
        && serde_json::from_slice::<serde_json::Value>(&body).unwrap()["start"].is_object()
    {
        let _ = held.send(());
        std::future::pending::<()>().await;
    }
    let mut lost = lose(&p, uri.path());
    let mut answer = None;
    if uri.path().ends_with("/poll")
        && let Some(fault) = p.poll.lock().unwrap().as_mut()
    {
        let poll: serde_json::Value = serde_json::from_slice(&body).unwrap();
        let matches = match &fault.release {
            Some(path) => poll.get("release").is_some() && path.is_file(),
            None => poll["exited"][0].is_object(),
        };
        if matches && fault.answer.is_some() {
            if let Some(path) = &fault.release {
                fs::remove_file(path).unwrap();
            }
            lost = match fault.loss {
                PollLoss::Request => 1,
                PollLoss::Response => 2,
            };
            answer = fault.answer.take();
        }
        let _ = fault.polls.send(poll);
    }
    let withheld = async {
        if let Some(answer) = answer {
            let _ = answer.await;
        }
    };
    if lost == 1 {
        withheld.await;
        return (StatusCode::BAD_GATEWAY, HeaderMap::new(), Bytes::new());
    }
    let offered = p.idle.receiver_count() > 0 && uri.path().ends_with("/poll") && {
        let poll: serde_json::Value = serde_json::from_slice(&body).unwrap();
        poll["room"].as_u64().is_some_and(|room| room > 0)
            && poll["tools"]
                .as_array()
                .is_some_and(|tools| tools.iter().any(|t| t == "claude"))
    };
    let mut request = p
        .client
        .request(method, format!("{}{uri}", p.core))
        .body(body);
    // A join has no token yet.
    for name in [
        "authorization",
        "content-type",
        "content-encoding",
        "git-protocol",
        "x-lina-claim",
    ] {
        if let Some(value) = headers.get(name) {
            request = request.header(name, value);
        }
    }
    let resp = request.send().await.unwrap();
    if lost == 2 {
        withheld.await;
        return (StatusCode::BAD_GATEWAY, HeaderMap::new(), Bytes::new());
    }
    let mut returned = HeaderMap::new();
    for name in ["content-type", "x-lina-end-digest", "x-lina-end-outcome"] {
        if let Some(v) = resp.headers().get(name) {
            returned.insert(name, v.clone());
        }
    }
    let pause = {
        let mut guard = p.pause_after.lock().unwrap();
        if guard.as_ref().is_some_and(|(s, _)| uri.path().ends_with(s)) {
            guard.take()
        } else {
            None
        }
    };
    if let Some((_, tx)) = pause {
        let _ = tx.send(());
        tokio::time::sleep(std::time::Duration::from_secs(30)).await;
    }
    let status = resp.status();
    let bytes = resp.bytes().await.unwrap();
    if offered && status.is_success() {
        let reply: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        if reply["prepare"].is_null() && reply["run"].is_null() {
            p.idle.send_replace(());
        }
    }
    (status, returned, bytes)
}

pub fn home(folder: &Path) -> PathBuf {
    folder.with_extension("home")
}

pub struct Runner {
    child: Child,
    log: tokio::sync::mpsc::UnboundedReceiver<String>,
}

impl Runner {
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
    pub fn start_at(
        folder: &Path,
        base: &str,
        token: &str,
        room: u32,
        bin: &Path,
        flags: &[&str],
    ) -> Self {
        Self::start_with(
            folder,
            &serde_json::json!({"core": base, "token": token, "room": room}),
            bin,
            flags,
            &[],
        )
    }
    /// A node whose owner enabled the external `agents` (lina#1824).
    pub fn start_with_agents(
        folder: &Path,
        base: &str,
        token: &str,
        bin: &Path,
        flags: &[&str],
        agents: &[&str],
        env_vars: &[(&str, &str)],
    ) -> Self {
        Self::start_with(
            folder,
            &serde_json::json!({"core": base, "token": token, "room": 2, "agents": agents}),
            bin,
            flags,
            env_vars,
        )
    }
    pub fn start_unconfined(folder: &Path, core: &Core, token: &str, bin: &Path) -> Self {
        Self::start_with(
            folder,
            &serde_json::json!({"core": base(core), "token": token, "room": 1, "unconfined": true}),
            bin,
            &[],
            &[],
        )
    }
    pub fn start_with_env(
        folder: &Path,
        base: &str,
        token: &str,
        room: u32,
        bin: &Path,
        flags: &[&str],
        env_vars: &[(&str, &str)],
    ) -> Self {
        Self::start_with(
            folder,
            &serde_json::json!({"core": base, "token": token, "room": room}),
            bin,
            flags,
            env_vars,
        )
    }
    pub fn start_live(
        folder: &Path,
        core: &Core,
        token: &str,
        cap: u32,
        bin: &Path,
        flags: &[&str],
    ) -> Self {
        Self::start_with(
            folder,
            &serde_json::json!({
                "core": base(core),
                "token": token,
                "room": cap,
                "capacity": {
                    "cap": cap,
                    "host_mib": 0,
                    "extra_reserve_mib": 0,
                    "role_mib": 0,
                    "host_cpus": 0,
                    "floor_mib": 0
                }
            }),
            bin,
            flags,
            &[],
        )
    }
    /// The next line of the node that contains `text`, once it is written.
    pub async fn logged(&mut self, text: &str) -> String {
        loop {
            let line = self.log.recv().await.unwrap();
            if line.contains(text) {
                return line;
            }
        }
    }
    pub fn pid(&self) -> u32 {
        self.child.id()
    }
    pub fn wait(&mut self) -> std::process::ExitStatus {
        self.child.wait().unwrap()
    }
    pub fn kill(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
    /// Stops the node and returns every line it wrote that [`Self::logged`] did not read.
    pub async fn stopped(&mut self) -> Vec<String> {
        self.kill();
        let mut lines = Vec::new();
        while let Some(line) = self.log.recv().await {
            lines.push(line);
        }
        lines
    }
    fn start_with(
        folder: &Path,
        state: &serde_json::Value,
        bin: &Path,
        flags: &[&str],
        env_vars: &[(&str, &str)],
    ) -> Self {
        fs::create_dir_all(folder).unwrap();
        fs::write(folder.join("state.json"), state.to_string()).unwrap();
        let path = env::join_paths([bin, Path::new("/usr/bin"), Path::new("/bin")]).unwrap();
        let home = home(folder);
        fs::create_dir_all(&home).unwrap();
        let mut child = Command::new(crate::support::sibling_bin("lina-node"))
            .arg("run")
            .arg(folder)
            .args(flags)
            .env("PATH", path)
            .env("HOME", home)
            .envs(GIT)
            .envs(env_vars.iter().copied())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let stderr = BufReader::new(child.stderr.take().unwrap());
        let (lines, log) = tokio::sync::mpsc::unbounded_channel();
        std::thread::spawn(move || {
            for line in stderr.lines().map_while(Result::ok) {
                eprintln!("{line}");
                let _ = lines.send(line);
            }
        });
        Self { child, log }
    }
}

impl Drop for Runner {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}
