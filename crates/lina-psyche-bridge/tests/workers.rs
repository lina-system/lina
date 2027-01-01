// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
//! Work on other machines over TLS, with Psyche's hub on a file as the local demo uses it. A machine
//! is either the worker of this crate or the test, which then speaks the protocol by hand.

#![cfg(unix)]

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::sync::mpsc::{Sender, channel};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use lina_contract::backend::*;
use lina_psyche_bridge::{PSYCHE_VERSION, Workers, worker};
use psyche_system::phoebe::Refusal;
use psyche_system::phoebe::http::HttpLink;
use psyche_system::phoebe::key::{Secret, Token};
use psyche_system::phoebe::records::{Ack, Body, Enroll, Exit, Held, Offer, Orders, Poll, Report};
use psyche_system::phoebe::worker::{Auth, Link, LinkError};
use serde_json::json;
use tokio::runtime::Runtime;

const SILENCE: Duration = Duration::from_millis(1500);
const LONG: Duration = Duration::from_secs(60);

fn eventually(what: &str, mut done: impl FnMut() -> bool) {
    let until = Instant::now() + Duration::from_secs(20);
    while !done() {
        assert!(Instant::now() < until, "timed out waiting for {what}");
        thread::sleep(Duration::from_millis(10));
    }
}

fn order(tool: &str, brief: &str) -> WorkOrder {
    WorkOrder {
        id: Uuid::random().unwrap(),
        tool: tool.into(),
        brief: brief.into(),
    }
}

#[derive(Default)]
struct Core {
    news: Mutex<Vec<(Uuid, u64, JobStep)>>,
    /// How often it cannot take the next news.
    away: Mutex<u32>,
}

impl WorkInbox for Core {
    fn accept(&self, order: Uuid, number: u64, step: JobStep) -> Result<(), Fault> {
        self.news.lock().unwrap().push((order, number, step));
        let mut away = self.away.lock().unwrap();
        if *away > 0 {
            *away -= 1;
            return Err(Fault::new(FaultKind::Transient, "away"));
        }
        Ok(())
    }
}

/// A core and the way to it. Dropping it is a shutdown.
struct Hub {
    workers: Arc<Workers>,
    core: Arc<Core>,
    url: String,
    run: Option<JoinHandle<()>>,
}

impl Hub {
    fn open(folder: &Path, listen: &str, silence: Duration) -> Self {
        let mut workers = Workers::in_file(&folder.join("hub.db"), silence).unwrap();
        let address = workers.listen(listen, &folder.join("hub.cert")).unwrap();
        let (workers, core) = (Arc::new(workers), Arc::new(Core::default()));
        let run = {
            let (workers, core) = (workers.clone(), core.clone());
            thread::spawn(move || workers.run(&*core))
        };
        Self {
            workers,
            core,
            url: format!("https://{address}"),
            run: Some(run),
        }
    }

    fn invite(&self, tool: &str) -> String {
        self.workers.invite(tool).unwrap()
    }

    fn steps(&self, order: &WorkOrder) -> Vec<JobStep> {
        let news = self.core.news.lock().unwrap();
        let about = news.iter().filter(|(id, ..)| *id == order.id);
        about.map(|(.., step)| step.clone()).collect()
    }

    /// Waits for the end of the work.
    fn end(&self, order: &WorkOrder) -> JobEnd {
        let mut end = None;
        eventually("the end of the work", || {
            end = self.steps(order).into_iter().find_map(|step| match step {
                JobStep::Ended(end) => Some(end),
                _ => None,
            });
            end.is_some()
        });
        end.unwrap()
    }
}

impl Drop for Hub {
    fn drop(&mut self) {
        self.workers.close();
        self.run.take().unwrap().join().unwrap();
    }
}

/// A machine that the test plays.
struct Machine {
    runtime: Runtime,
    link: HttpLink,
    auth: Auth,
}

fn link(url: &str, token: &Token) -> HttpLink {
    HttpLink::new(url, token.pin.as_ref()).unwrap()
}

fn enroll(token: &Token, key: &Secret) -> Enroll {
    Enroll {
        invite: token.invite.clone(),
        secret: token.secret.clone(),
        key: key.digest(),
        name: "by hand".into(),
        facts: Default::default(),
    }
}

impl Machine {
    fn join(hub: &Hub, tool: &str) -> Self {
        let runtime = Runtime::new().unwrap();
        let token = Token::parse(&hub.invite(tool)).unwrap();
        let key = Secret::fresh().unwrap();
        let link = link(&hub.url, &token);
        let node = runtime.block_on(link.enroll(enroll(&token, &key))).unwrap();
        let auth = Auth::new(&node, key.reveal());
        Self {
            runtime,
            link,
            auth,
        }
    }

    fn poll(&self, held: &[&Offer]) -> Orders {
        self.poll_as(Some(PSYCHE_VERSION), held)
    }

    /// As a worker of this version of Psyche. One from before the versions names none.
    fn poll_as(&self, version: Option<&str>, held: &[&Offer]) -> Orders {
        let held = held.iter().map(|offer| Held {
            job: offer.job.clone(),
            epoch: offer.epoch,
            ending: false,
        });
        let held: Vec<_> = held.collect();
        let poll = Poll {
            version: version.map(str::to_owned),
            room: 1 - held.len(),
            held,
            wait: 0,
        };
        let answer = self.link.poll(self.auth.clone(), poll);
        self.runtime.block_on(answer).unwrap()
    }

    fn take(&self) -> Offer {
        let mut offer = None;
        eventually("an offer", || {
            offer = self.poll(&[]).offers.pop();
            offer.is_some()
        });
        offer.unwrap()
    }

    fn stops(&self, offer: &Offer) -> bool {
        self.poll(&[offer]).stops == [(offer.job.clone(), offer.epoch)]
    }

    fn report(&self, offer: &Offer, body: Body) -> Ack {
        let report = Report {
            job: offer.job.clone(),
            epoch: offer.epoch,
            n: 1,
            body,
        };
        let acks = self.link.report(self.auth.clone(), vec![report]);
        self.runtime.block_on(acks).unwrap()[0]
    }

    fn finish(&self, offer: &Offer, text: &str) -> Ack {
        let result = json!({ "exit_code": 0, "result": text });
        self.report(offer, Body::Finished { ok: true, result })
    }
}

/// The worker of this crate, in this process.
struct Worker {
    quit: Option<Sender<()>>,
    work: Option<JoinHandle<Result<(), Fault>>>,
}

impl Worker {
    fn start(folder: &Path, script: &str) -> Self {
        let program = folder.join("tool");
        fs::write(&program, format!("#!/bin/sh\n{script}\n")).unwrap();
        fs::set_permissions(&program, fs::Permissions::from_mode(0o700)).unwrap();
        let (quit, asked) = channel::<()>();
        let folder = folder.join("worker");
        let work = thread::spawn(move || {
            worker::work(&folder, &program, move || {
                let _ = asked.recv();
            })
        });
        Self {
            quit: Some(quit),
            work: Some(work),
        }
    }
}

impl Drop for Worker {
    fn drop(&mut self) {
        drop(self.quit.take());
        self.work.take().unwrap().join().unwrap().unwrap();
    }
}

#[test]
fn a_tool_gets_the_brief_and_nothing_of_the_machine_and_its_report_comes_back() {
    let folder = tempfile::tempdir().unwrap();
    let hub = Hub::open(folder.path(), "127.0.0.1:0", LONG);
    let home = folder.path().join("worker");
    worker::join(&home, &hub.url, &hub.invite("demo"), "a").unwrap();
    let _worker = Worker::start(
        folder.path(),
        r#"brief=$(cat)
case "$brief" in
env) exec /usr/bin/env ;;
long) exec head -c 131073 /dev/zero ;;
limit) exec head -c 131072 /dev/zero ;;
bytes) printf '\377' ;;
fails) echo half; echo secret >&2; exit 3 ;;
xxx*) echo "${#brief}" ;;
*) echo "$# $brief" ;;
esac"#,
    );
    // What looks like a command to a shell is only text.
    let text = "사진 정리: $(id) `id` \"quoted\" ; rm -rf ~\nsecond line";
    let big = "x".repeat(300_000);
    let orders = [text, "env", "long", "limit", "bytes", "fails", &big].map(|b| order("demo", b));
    hub.workers.keep(orders.to_vec());
    let [said, env, long, limit, bytes, fails, big] = orders.each_ref().map(|order| hub.end(order));

    assert!(said.finished);
    assert_eq!(said.result.unwrap(), format!("0 {text}\n"));
    let env = env.result.unwrap();
    let names: Vec<_> = env
        .lines()
        .filter_map(|line| line.split('=').next())
        .collect();
    // The tool of this test is a shell, which sets the last three itself.
    let allowed = ["PSYCHE_FLEET_RUN", "PWD", "SHLVL", "_"];
    assert!(names.iter().all(|name| allowed.contains(name)), "{env}");
    assert_eq!(limit.result.unwrap().len(), 131_072);
    for wrong in [long, bytes] {
        assert_eq!((wrong.finished, wrong.exit_code), (false, Some(1)));
        assert_eq!(wrong.result, None);
    }
    assert_eq!((fails.finished, fails.exit_code), (false, Some(3)));
    assert_eq!(fails.result.as_deref(), Some("half\n"), "no errors of it");
    assert_eq!(big.result.as_deref(), Some("300000\n"));
    // Neither the brief nor the report stays on the machine.
    assert_eq!(fs::read_dir(home.join("runs")).unwrap().count(), 0);
}

#[test]
fn a_silent_machine_loses_its_work_and_its_late_result_changes_nothing() {
    let folder = tempfile::tempdir().unwrap();
    let hub = Hub::open(folder.path(), "127.0.0.1:0", SILENCE);
    let (a, b) = (Machine::join(&hub, "demo"), Machine::join(&hub, "demo"));
    let wanted = order("demo", "slowly");
    hub.workers.keep(vec![wanted.clone()]);
    let old = a.take();
    assert_eq!(old.payload["brief"], "slowly");
    for _ in 0..5 {
        thread::sleep(SILENCE / 3);
        assert!(!a.stops(&old), "it is renewed");
        assert_eq!(b.poll(&[]).offers, [], "node a has it");
    }
    let new = b.take();
    assert_eq!(new.job, old.job);
    assert!(a.stops(&old));
    assert_eq!(a.finish(&old, "old"), Ack::Stale);
    assert_eq!(b.finish(&new, "new"), Ack::Committed);
    assert_eq!(b.finish(&new, "newer"), Ack::Repeated);
    let end = hub.end(&wanted);
    assert_eq!(end.result.as_deref(), Some("new"));
    assert_eq!(a.finish(&old, "old"), Ack::Repeated);
    thread::sleep(Duration::from_millis(100));
    let steps = hub.steps(&wanted);
    assert!(
        matches!(
            &steps[..],
            [
                JobStep::Started { .. },
                JobStep::Lost,
                JobStep::Started { .. },
                JobStep::Ended(_)
            ]
        ),
        "{steps:?}"
    );
}

#[test]
fn work_that_nobody_finishes_ends_after_five_tries() {
    let folder = tempfile::tempdir().unwrap();
    let silence = Duration::from_millis(300);
    let hub = Hub::open(folder.path(), "127.0.0.1:0", silence);
    // A machine that asks again gets the same offer again, so two take turns.
    let machines = [Machine::join(&hub, "demo"), Machine::join(&hub, "demo")];
    let [silent, returned] = ["is never heard of", "is given back"].map(|b| order("demo", b));
    hub.workers.keep(vec![silent.clone()]);
    for epoch in 1..=5 {
        assert_eq!(machines[epoch as usize % 2].take().epoch, epoch);
        eventually("the loss", || hub.steps(&silent).len() as u64 == 2 * epoch);
    }
    let end = hub.end(&silent);
    assert_eq!((end.finished, end.exit_code), (false, None));

    hub.workers.keep(vec![returned.clone()]);
    let machine = &machines[0];
    for _ in 0..5 {
        let exit = Exit::default();
        machine.report(&machine.take(), Body::Terminated { exit });
    }
    assert!(!hub.end(&returned).finished);
    assert_eq!(machine.poll(&[]).offers, []);
}

#[test]
fn work_that_is_no_longer_wanted_is_stopped_and_other_work_goes_on() {
    let folder = tempfile::tempdir().unwrap();
    let hub = Hub::open(folder.path(), "127.0.0.1:0", SILENCE);
    let (a, b) = (Machine::join(&hub, "demo"), Machine::join(&hub, "demo"));
    let (old, other) = (order("demo", "the draft"), order("demo", "the garden"));
    hub.workers.keep(vec![old.clone(), other.clone()]);
    let (first, second) = (a.take(), b.take());
    hub.workers.keep(vec![other.clone()]);
    eventually("the stop", || a.stops(&first));
    assert!(!b.stops(&second));
    let exit = Exit::default();
    a.report(&first, Body::Terminated { exit });
    assert_eq!(a.poll(&[]).offers, []);
    b.finish(&second, "roses");
    assert!(hub.end(&other).finished);
    let ended = |step: &JobStep| matches!(step, JobStep::Ended(_));
    assert!(!hub.steps(&old).iter().any(ended));
}

#[test]
fn only_an_invited_machine_gets_in_and_only_to_work_for_its_tool() {
    let folder = tempfile::tempdir().unwrap();
    let hub = Hub::open(folder.path(), "127.0.0.1:0", LONG);
    let runtime = Runtime::new().unwrap();
    let refused = |answer| match answer {
        Err(LinkError::Refused(refusal)) => refusal,
        other => panic!("{other:?}"),
    };
    let invitation = hub.invite("demo");
    let token = Token::parse(&invitation).unwrap();
    let way = link(&hub.url, &token);
    let key = Secret::fresh().unwrap();
    let mut guessed = token.clone();
    guessed.secret = Secret::fresh().unwrap();
    let guess = runtime.block_on(way.enroll(enroll(&guessed, &key)));
    assert_eq!(refused(guess), Refusal::Invite);
    let node = runtime.block_on(way.enroll(enroll(&token, &key))).unwrap();
    let home = folder.path().join("second");
    let second = worker::join(&home, &hub.url, &invitation, "b").unwrap_err();
    assert!(second.message.contains("used"), "{second}");

    // Another key than the one that it joined with.
    let poll = || Poll {
        version: Some(PSYCHE_VERSION.into()),
        held: vec![],
        room: 1,
        wait: 0,
    };
    let stranger = Auth::new(&node, Secret::fresh().unwrap().reveal());
    let answer = runtime
        .block_on(way.poll(stranger, poll()))
        .map(|_| String::new());
    assert_eq!(refused(answer), Refusal::Key);

    // A hub with another certificate is not the one that invited it.
    let elsewhere = tempfile::tempdir().unwrap();
    let other = Hub::open(elsewhere.path(), "127.0.0.1:0", LONG);
    let fault = worker::join(&home, &other.url, &hub.invite("demo"), "b").unwrap_err();
    assert!(fault.message.contains("cannot be reached"), "{fault}");

    let (songs, photos) = (Machine::join(&hub, "songs"), Machine::join(&hub, "photos"));
    hub.workers.keep(vec![order("photos", "sort them")]);
    let offer = photos.take();
    assert_eq!(offer.payload["tool"], "photos");
    assert_eq!(songs.poll(&[]).offers, []);
}

#[test]
fn a_worker_of_another_version_gets_no_work_until_it_is_brought_up_to_date() {
    let folder = tempfile::tempdir().unwrap();
    let hub = Hub::open(folder.path(), "127.0.0.1:0", LONG);
    let (machine, other) = (Machine::join(&hub, "demo"), Machine::join(&hub, "songs"));
    let wanted = order("demo", "the garden");
    hub.workers
        .keep(vec![wanted.clone(), order("songs", "a tune")]);
    // The hub got its orders in this sequence, so the first one waits by now.
    other.take();
    for version in [None, Some("0.0.0"), Some("no version")] {
        assert_eq!(machine.poll_as(version, &[]).offers, [], "{version:?}");
    }
    machine.finish(&machine.take(), "roses");
    assert!(hub.end(&wanted).finished);
}

#[test]
fn news_that_the_core_could_not_take_comes_again_under_its_number() {
    let folder = tempfile::tempdir().unwrap();
    let hub = Hub::open(folder.path(), "127.0.0.1:0", LONG);
    *hub.core.away.lock().unwrap() = 1;
    let machine = Machine::join(&hub, "demo");
    let wanted = order("demo", "once");
    hub.workers.keep(vec![wanted.clone()]);
    machine.finish(&machine.take(), "done");
    hub.end(&wanted);
    let news = hub.core.news.lock().unwrap();
    assert_eq!(news[0], news[1]);
    assert!(news[1].1 < news[2].1);
    assert_eq!(news.len(), 3);
}

#[test]
fn a_restart_of_the_core_keeps_its_machines_and_the_work_on_them() {
    let folder = tempfile::tempdir().unwrap();
    let hub = Hub::open(folder.path(), "127.0.0.1:0", LONG);
    let machine = Machine::join(&hub, "demo");
    let (wanted, left) = (order("demo", "goes on"), order("demo", "of an old life"));
    hub.workers.keep(vec![wanted.clone(), left]);
    let offer = machine.take();
    let address = hub.url.strip_prefix("https://").unwrap().to_owned();
    drop(hub);
    let hub = Hub::open(folder.path(), &address, LONG);
    // Until the core has read its journal, nothing of it is stopped or told.
    assert!(!machine.stops(&offer));
    machine.finish(&offer, "the result");
    thread::sleep(Duration::from_millis(200));
    assert_eq!(hub.steps(&wanted), []);
    hub.workers.keep(vec![wanted.clone()]);
    assert_eq!(hub.end(&wanted).result.as_deref(), Some("the result"));
    hub.workers.keep(vec![]);
    thread::sleep(Duration::from_millis(200));
    assert_eq!(machine.poll(&[]).offers, [], "what is left is not wanted");
}

/// A worker finishes `brief` while the core is away and is then started again.
/// Gives the folder, the new worker and the address of the core.
fn finished_during_an_outage(wanted: &WorkOrder) -> (tempfile::TempDir, Worker, String) {
    const TOOL: &str = r#"read -r brief
echo "$brief" >> "${0%/*}/starts"
while [ ! -e "${0%/*}/go" ]; do sleep 0.02; done
echo "result of $brief""#;
    let folder = tempfile::tempdir().unwrap();
    let path = |name: &str| folder.path().join(name);
    let hub = Hub::open(folder.path(), "127.0.0.1:0", LONG);
    worker::join(&path("worker"), &hub.url, &hub.invite("demo"), "a").unwrap();
    let worker = Worker::start(folder.path(), TOOL);
    hub.workers.keep(vec![wanted.clone()]);
    eventually("the start", || path("starts").exists());
    eventually("the news of it", || !hub.steps(wanted).is_empty());
    let address = hub.url.strip_prefix("https://").unwrap().to_owned();
    drop(hub);
    fs::write(path("go"), "").unwrap();
    // The report leaves this folder when the worker has read it.
    eventually("the end of the tool", || {
        fs::read_dir(path("worker/runs")).unwrap().count() == 0
    });
    thread::sleep(Duration::from_millis(200));
    drop(worker);
    let worker = Worker::start(folder.path(), TOOL);
    (folder, worker, address)
}

#[test]
fn a_restarted_worker_still_delivers_what_it_finished_while_the_core_was_away() {
    let wanted = order("demo", "the photos");
    let (folder, _worker, address) = finished_during_an_outage(&wanted);
    let hub = Hub::open(folder.path(), &address, LONG);
    hub.workers.keep(vec![wanted.clone()]);
    let end = hub.end(&wanted);
    assert_eq!(end.result.as_deref(), Some("result of the photos\n"));
    // The machine is free again, and the first work did not start twice.
    let next = order("demo", "the songs");
    hub.workers.keep(vec![wanted.clone(), next.clone()]);
    assert!(hub.end(&next).finished);
    let starts = fs::read_to_string(folder.path().join("starts")).unwrap();
    assert_eq!(starts, "the photos\nthe songs\n");
    assert_eq!(hub.steps(&wanted).len(), 1, "it ended once");
}

#[test]
fn a_result_that_nobody_wants_after_an_outage_frees_the_machine_and_is_not_made_again() {
    let old = order("demo", "the draft");
    let (folder, _worker, address) = finished_during_an_outage(&old);
    let hub = Hub::open(folder.path(), &address, LONG);
    let next = order("demo", "the songs");
    hub.workers.keep(vec![next.clone()]);
    assert!(hub.end(&next).finished);
    let starts = fs::read_to_string(folder.path().join("starts")).unwrap();
    assert_eq!(starts, "the draft\nthe songs\n");
}

#[test]
fn a_stopped_tool_is_gone_before_its_machine_starts_the_next_work() {
    let folder = tempfile::tempdir().unwrap();
    let hub = Hub::open(folder.path(), "127.0.0.1:0", LONG);
    let home = folder.path().join("worker");
    worker::join(&home, &hub.url, &hub.invite("demo"), "a").unwrap();
    // The first one does not listen to a polite request.
    let _worker = Worker::start(
        folder.path(),
        r#"read -r brief
pid="${0%/*}/pid"
if [ "$brief" = hang ]; then
    trap '' TERM
    echo $$ > "$pid.new" && mv "$pid.new" "$pid"
    while :; do sleep 0.05; done
fi
kill -0 "$(cat "$pid")" 2>/dev/null && echo both || echo alone"#,
    );
    let (hang, next) = (order("demo", "hang"), order("demo", "next"));
    hub.workers.keep(vec![hang]);
    eventually("the start", || folder.path().join("pid").exists());
    hub.workers.keep(vec![next.clone()]);
    assert_eq!(hub.end(&next).result.as_deref(), Some("alone\n"));
}

#[test]
fn work_that_the_hub_refuses_is_reported_as_not_done() {
    let folder = tempfile::tempdir().unwrap();
    let hub = Hub::open(folder.path(), "127.0.0.1:0", LONG);
    let long = order("demo", &"x".repeat(1 << 20));
    let good = order("demo", "short");
    hub.workers.keep(vec![long.clone(), good.clone()]);
    assert!(!hub.end(&long).finished);
    let machine = Machine::join(&hub, "demo");
    assert_eq!(machine.take().payload["brief"], "short");
}

#[test]
fn a_worker_says_what_it_lacks_before_it_works() {
    let folder = tempfile::tempdir().unwrap();
    let home = folder.path().join("worker");
    let problem = |program: &str| {
        let work = worker::work(&home, Path::new(program), || {});
        work.unwrap_err().message
    };
    assert!(problem("/no/such/tool").contains("not a program"));
    assert!(problem("/etc/passwd").contains("not a program"));
    assert!(problem("/bin/sh").contains("not joined"));
    let fault = worker::join(&home, "https://127.0.0.1:1", "nonsense", "a").unwrap_err();
    assert!(!fault.message.contains("nonsense"), "{fault}");
}
