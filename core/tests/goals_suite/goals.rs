use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, SystemTime};

use lina_core::goals::{
    self, Answer, Answered, Check, Claim, Claimed, End, EndedBy, GoalId, NewTask, NewTodo,
    OpenedBy, Reading, RunId, Source, TaskId, TaskKind, Verdict,
};
use lina_core::nodes::{self, Gpu, MachineId, Os};
use lina_core::store::{AgentId, CoreLock, Store, StoreError};
use serde_json::{Value, json};
use tokio_postgres::error::SqlState;
use uuid::Uuid;

use crate::support::Database;
use crate::{
    close_todo, db_init, facts, new_task, new_todo, open_goal, open_todo, plan, queue,
    revise_settings, set_agents, store,
};

const LEASE: Duration = Duration::from_secs(600);
const HOLD: Duration = Duration::from_secs(1800);
const HELD: &str = "judgement to-dos are at the ceiling";
const END: End<'static> = End {
    cause: "exit",
    exit_code: Some(0),
    result: Some("done"),
    head: None,
};

struct Rec {
    db: Database,
    s: Store,
    agent: AgentId,
}
impl Rec {
    async fn new(name: &str, pool: usize) -> Self {
        let db = db_init(name, &["alpha"]);
        Self {
            s: store(&db, pool).await,
            db,
            agent: AgentId::new("alpha"),
        }
    }
    async fn goal(&self, t: &str) -> GoalId {
        open_goal(&self.s, "alpha", t, None).await
    }
    async fn m(&self, n: &str) -> MachineId {
        sh! { &self.s, |tx| Ok(nodes::machine_invite(tx, n, &self.agent, n, LEASE).await?.unwrap()) }
    }
    async fn add(&self, g: GoalId, ts: &[NewTask]) -> Vec<TaskId> {
        plan(&self.s, g, ts).await
    }
    async fn t(&self, g: GoalId, n: &str) -> TaskId {
        self.add(g, &[new_task(n, &[])]).await[0]
    }
    async fn q(&self, t: TaskId, tl: Option<&str>) -> Option<RunId> {
        queue(&self.s, t, tl).await
    }
    async fn q0(&self, t: TaskId) -> RunId {
        self.q(t, None).await.unwrap()
    }
    async fn q1(&self, g: GoalId, t: &str) -> (TaskId, RunId) {
        let x = self.t(g, t).await;
        (x, self.q0(x).await)
    }
    async fn c_opt(&self, m: MachineId, t: &str, gpus: &[u32], l: Duration) -> Option<Claimed> {
        sh! { &self.s, |tx| goals::run_claim(tx, m, &[t.to_owned()], gpus, l).await }
    }
    async fn claim(&self, m: MachineId, t: &str, l: Duration) -> Claimed {
        self.c_opt(m, t, &[], l).await.expect("run")
    }
    async fn c(&self, m: MachineId, t: &str) -> Claimed {
        self.claim(m, t, LEASE).await
    }
    async fn end_q(&self, t: TaskId, m: MachineId) -> RunId {
        let (r, c) = (self.q0(t).await, self.c(m, "codex").await);
        ok! { self.end(r, c.claim).await };
        r
    }
    async fn see(&self, n: &str, os: Os, t: &str, gpus: Vec<Gpu>) -> MachineId {
        let (m, f) = (self.m(n).await, facts(os, gpus, 1, 32, 128_000));
        sh! { &self.s, |tx| nodes::machine_seen(tx, m, &[t.to_owned()], &f).await };
        m
    }
    async fn gpu(&self, n: &str, t: &str, idx: u32) -> MachineId {
        self.see(
            n,
            Os::Linux,
            t,
            vec![Gpu {
                index: idx,
                memory: 24_000,
                vendor: Some(nodes::GpuVendor::Nvidia),
            }],
        )
        .await
    }
    async fn end(&self, r: RunId, c: Claim) -> bool {
        sh! { &self.s, |tx| goals::run_end(tx, r, c, END).await }
    }
    async fn chk(&self, r: RunId, c: Check<'_>) -> bool {
        sh! { &self.s, |tx| goals::run_check(tx, r, c).await }
    }
    async fn verd(&self, r: RunId, v: Verdict, w: &str) -> bool {
        sh! { &self.s, |tx| goals::run_verdict(tx, r, &self.agent, v, w).await }
    }
    async fn lost(&self, r: RunId) -> bool {
        sh! { &self.s, |tx| goals::run_lost(tx, r).await }
    }
    async fn take(&self, m: MachineId, t: &str) -> Option<Claimed> {
        sh! { &self.s, |tx| goals::run_take(tx, m, &[t.into()], &[], HOLD, LEASE).await }
    }
    async fn stand(&self, g: GoalId) -> (goals::Stand, SystemTime) {
        sh! { &self.s, |tx| Ok((goals::stand(tx, g).await?.unwrap(), tx.query_one("SELECT changed_at FROM goals.goals WHERE goal_id = $1", &[&g.0]).await?.get(0))) }
    }
    async fn st(&self, g: GoalId, rd: Reading, det: &[&str]) {
        let (s, _) = self.stand(g).await;
        eq! { (s.reading, s.detail), (rd, strs(det)) };
    }
    async fn item(&self, id: Uuid, h: Duration) -> Value {
        serde_json::to_value(sh! { &self.s, |tx| goals::item(tx, id, h).await }).unwrap()
    }
    async fn one(&self, sql: &str, id: Uuid) -> String {
        q1! { &self.s, sql, id }
    }
    async fn rst(&self, r: RunId) -> String {
        self.one("SELECT state FROM goals.runs WHERE run_id = $1", r.0)
            .await
    }
    async fn tst(&self, t: TaskId) -> String {
        self.one("SELECT state FROM goals.tasks WHERE task_id = $1", t.0)
            .await
    }
    async fn age(&self, run: RunId, ran: &str, silent: &str) {
        ex! { &self.s, &format!("UPDATE goals.runs SET lease_until = now() - interval '{silent}', state_at = now() - interval '{silent}' - interval '{ran}' WHERE run_id = $1"), run.0 };
    }
    async fn evs(&self, cur: i64) -> (Vec<(String, String, String)>, i64) {
        let evs = self.s.events_after(cur).await.unwrap();
        let next = evs.last().map_or(cur, |e| e.seq);
        (
            evs.into_iter().map(|e| (e.source, e.kind, e.id)).collect(),
            next,
        )
    }
}

fn strs(xs: &[&str]) -> Vec<String> {
    xs.iter().map(|s| (*s).to_owned()).collect()
}
fn ev(k: &str, id: Uuid) -> (String, String, String) {
    ("goals".into(), k.into(), id.to_string())
}

struct Walk<'a> {
    r: &'a Rec,
    goal: GoalId,
    cur: i64,
    since: SystemTime,
}
impl Walk<'_> {
    async fn step(&mut self, exp: Vec<(String, String, String)>, rd: Reading, det: &[&str]) {
        let (got, next) = self.r.evs(self.cur).await;
        eq! { got, exp };
        self.cur = next;
        let (st, ch) = self.r.stand(self.goal).await;
        eq! { (st.reading, st.detail, st.since), (rd, strs(det), ch) };
        ok! { st.since >= self.since, "since went back" };
        self.since = st.since;
    }
    async fn w(&mut self, ps: &[(&str, Uuid)], rd: Reading, det: &[&str]) {
        self.step(ps.iter().map(|(k, id)| ev(k, *id)).collect(), rd, det)
            .await;
    }
}
macro_rules! w {
    ($w:expr, $p:expr, $r:expr, $d:expr) => {
        $w.w($p, $r, $d).await
    };
    ($w:expr, $k:expr, $i:expr, $r:expr, $d:expr) => {
        $w.w(&[($k, $i)], $r, $d).await
    };
}

#[tokio::test]
async fn every_change_appends_its_events_and_the_reading_follows_the_rows() {
    use Reading::*;
    let r = Rec::new("work_one_event", 2).await;
    let start = r.s.last_event().await.unwrap();
    let m = r.m("box").await;
    let (evs, cur) = r.evs(start).await;
    eq! { evs, [ev("machine", m.0)] };
    let goal = r.goal("ship it").await;
    let mut w = Walk {
        r: &r,
        goal,
        cur,
        since: SystemTime::UNIX_EPOCH,
    };
    w! { w, "goal", goal.0, Running, &["plan"] };
    let ts = r
        .add(goal, &[new_task("one", &[]), new_task("two", &[1])])
        .await;
    let (one, two) = (ts[0], ts[1]);
    w! { w, &[("task", one.0), ("task", two.0)], Waiting, &["to start: one"] };
    let run = r.q0(one).await;
    w! { w, "run", run.0, Waiting, &["queued: one"] };
    let cl = r.c(m, "codex").await;
    eq! { (cl.run, cl.task), (run, one) };
    w! { w, "run", run.0, Waiting, &["run on box: one"] };

    ex! { &r.s, "INSERT INTO public.events (source, kind, id) VALUES ('talk', 'message', 'alpha')" };
    ok! { r.end(run, cl.claim).await };
    w.step(
        vec![
            ("talk".into(), "message".into(), "alpha".into()),
            ev("run", run.0),
        ],
        Waiting,
        &["checks: one"],
    )
    .await;
    ok! { r.chk(run, Check::Unverified("tests are flaky")).await };
    w! { w, "run", run.0, Running, &["verify: one"] };
    for rd in [Running, Running, Stuck] {
        ok! { sh! { &r.s, |tx| goals::goal_wake(tx, goal).await } };
        w! { w, "goal", goal.0, rd, &["verify: one"] };
    }
    ok! { r.verd(run, Verdict::Accepted, "fine").await };
    w! { w, &[("run", run.0), ("task", one.0)], Waiting, &["to start: two"] };
    let wakes: (i32, i32) = sh! { &r.s, |tx| { let r = tx.query_one("SELECT wake_tries, wakes FROM goals.goals WHERE goal_id = $1", &[&goal.0]).await?; Ok((r.get(0), r.get(1))) } };
    eq! { wakes, (0, 3) };
    let opened = open_todo(&r.s, "alpha", new_todo(Some(goal), None, "pick a name"))
        .await
        .unwrap();
    w! { w, "todo", opened.0, Waiting, &["to start: two", "pick a name"] };
    ok! { close_todo(&r.s, opened, Some("lina"), EndedBy::Person).await };
    w! { w, &[("todo", opened.0), ("goal", goal.0)], Waiting, &["to start: two"] };
    ok! { sh! { &r.s, |tx| goals::goal_stop(tx, goal, "person said stop").await } };
    w! { w, "goal", goal.0, Stopped, &["person said stop"] };
    ok! { sh! { &r.s, |tx| goals::goal_resume(tx, goal).await } };
    w! { w, "goal", goal.0, Waiting, &["to start: two"] };
    ok! { sh! { &r.s, |tx| goals::plan_change(tx, goal, &[], &[(two, "not needed")]).await }.is_empty() };
    w! { w, "task", two.0, Running, &["decide what is next"] };
    ok! { sh! { &r.s, |tx| goals::goal_done(tx, goal, Some("one is done"), &["small tasks".into()], &["flaky tests".into()]).await } };
    w! { w, "goal", goal.0, Done, &[] };
    let (worked, failed, redos): (Option<Vec<String>>, Option<Vec<String>>, Value) = sh! { &r.s, |tx| {
        let r = tx.query_one("SELECT r.worked, r.failed, (SELECT jsonb_agg(jsonb_build_object('task', t.title, 'what', 'task dropped', 'cause', t.state_why)) FROM goals.tasks AS t WHERE t.goal_id = r.goal_id AND t.state = 'dropped') FROM goals.retros AS r WHERE r.goal_id = $1", &[&goal.0]).await?;
        Ok((r.get(0), r.get(1), r.get(2)))
    } };
    eq! { (worked, failed, redos), (Some(vec!["small tasks".into()]), Some(vec!["flaky tests".into()]), json!([{"task": "two", "what": "task dropped", "cause": "not needed"}])) };
}

#[tokio::test]
async fn a_stopped_task_keeps_its_run_history_without_running_until_a_retry() {
    let r = Rec::new("task_run_history", 2).await;
    let goal = r.goal("Paint the shed").await;
    let (task, run) = r.q1(goal, "Pick a colour").await;
    let machine = r.m("box").await;
    assert_eq!(r.c(machine, "codex").await.run, run);
    assert_eq!(r.item(task.0, HOLD).await["state"], "running");

    assert!(sh! { &r.s, |tx| goals::goal_stop(tx, goal, "pause").await });
    let stopped = r.item(task.0, HOLD).await;
    assert_eq!(stopped["task"]["runs"][0]["state"], "cancelled");
    assert_eq!(stopped["state"], "stopped");

    assert!(sh! { &r.s, |tx| goals::goal_resume(tx, goal).await });
    assert_ne!(r.item(task.0, HOLD).await["state"], "running");
    let retry = r.q0(task).await;
    assert_eq!(r.c(machine, "codex").await.run, retry);
    assert_eq!(r.item(task.0, HOLD).await["state"], "running");
}

#[tokio::test(flavor = "multi_thread")]
async fn two_writers_on_one_goal_leave_one_gapless_ordered_event_log() {
    const N: usize = 20;
    let r = Rec::new("work_two_writers", 3).await;
    let (goal, start, done) = (
        r.goal("race").await,
        r.s.last_event().await.unwrap(),
        AtomicBool::new(false),
    );
    let writer = async |repo: &'static str| {
        for i in 0..N {
            let code = NewTask {
                kind: TaskKind::Code {
                    repo: repo.into(),
                    base: None,
                },
                ..new_task(&format!("{repo} {i}"), &[])
            };
            ok! { r.q(r.add(goal, &[code]).await[0], None).await.is_some() };
        }
    };
    let writers = async {
        tokio::join!(writer("repo-a"), writer("repo-b"));
        done.store(true, Ordering::SeqCst);
    };
    let reader = async {
        let (mut seen, mut cur) = (Vec::new(), start);
        while !done.load(Ordering::SeqCst) {
            for e in r.s.events_after(cur).await.unwrap() {
                cur = e.seq;
                seen.push(e.seq);
            }
        }
        (seen, cur)
    };
    let ((), (mut seen, cur)) = tokio::join!(writers, reader);
    seen.extend(r.s.events_after(cur).await.unwrap().iter().map(|e| e.seq));
    let table: Vec<i64> = sh! { &r.s, |tx| Ok(tx.query("SELECT seq FROM public.events WHERE seq > $1 ORDER BY seq", &[&start]).await?.iter().map(|r| r.get(0)).collect()) };
    eq! { (seen, table.len()), (table.clone(), 2 * N * 2) };
    ok! { table.windows(2).all(|p| p[0] < p[1]) };
    let tasks: Vec<(String, Uuid, Option<String>, String)> = sh! { &r.s, |tx| Ok(tx.query("SELECT t.title, t.goal_id, t.repo, g.agent FROM goals.tasks t JOIN goals.goals g USING (goal_id) ORDER BY t.n", &[]).await?.iter().map(|r| (r.get(0), r.get(1), r.get(2), r.get(3))).collect()) };
    eq! { tasks.len(), 2 * N };
    for (title, gid, repo, agent) in tasks {
        eq! { (gid, agent.as_str(), repo.as_deref()), (goal.0, "alpha", title.split_once(' ').map(|(r, _)| r)) };
    }
}

#[tokio::test]
async fn an_interrupted_hand_off_resumes_without_a_second_run() {
    let r = Rec::new("work_hand_off", 2).await;
    let dsn = r.db.app_dsn();
    let (lock, m, goal) = (
        CoreLock::take(&dsn).await.unwrap(),
        r.m("box").await,
        r.goal("hand off").await,
    );
    let task = r.t(goal, "one").await;
    let runs = "SELECT count(*)::text FROM goals.runs WHERE task_id = $1";
    let cur = r.s.last_event().await.unwrap();
    let failed = r.s.shared(async |tx| {
        ok! { goals::run_queue(tx, task, goals::NewRun { brief: "go", started_by: goals::StartedBy::Plan, tool: None }).await?.is_some() };
        tx.execute("SELECT 1 / 0", &[]).await?;
        Ok(())
    }).await;
    ok! { failed.is_err() && r.one(runs, task.0).await == "0" && r.evs(cur).await.0.is_empty() };
    let run = r.q0(task).await;
    let Rec { db, s, .. } = r;
    drop(s);
    drop(lock);
    let mut lock = CoreLock::take(&dsn).await;
    for _ in 0..50 {
        if !matches!(lock, Err(StoreError::Locked)) {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
        lock = CoreLock::take(&dsn).await;
    }
    let _lock = lock.unwrap();
    let r = Rec {
        s: Store::connect(&dsn, 2).await.unwrap(),
        db,
        agent: AgentId::new("alpha"),
    };
    eq! { (r.q(task, None).await, r.c(m, "codex").await.run), (None, run) };
    eq! { (r.one(runs, task.0).await, r.one("SELECT count(*)::text FROM public.events WHERE source = 'goals' AND id = $1::uuid::text", run.0).await), ("1".into(), "2".into()) };
}

#[tokio::test]
async fn reading_the_record_changes_no_row() {
    let r = Rec::new("work_reads", 2).await;
    let (m, goal) = (r.m("box").await, r.goal("read me").await);
    let ts = r
        .add(goal, &[new_task("one", &[]), new_task("two", &[])])
        .await;
    r.q0(ts[0]).await;
    r.c(m, "codex").await;
    open_todo(&r.s, "alpha", new_todo(None, Some(ts[1]), "which one"))
        .await
        .unwrap();
    let tables = [
        "public.nodes",
        "goals.goals",
        "goals.tasks",
        "goals.runs",
        "goals.artifacts",
        "goals.todos",
        "goals.retros",
        "public.routines",
        "public.fires",
        "public.events",
    ];
    let fp = async || {
        sh! { &r.s, |tx| {
            let mut prints: Vec<String> = Vec::new();
            for t in tables { prints.push(tx.query_one(&format!("SELECT md5(coalesce(string_agg(t::text, '|' ORDER BY t::text), '')) FROM {t} t"), &[]).await?.get(0)); }
            Ok(prints)
        } }
    };
    let before = fp().await;
    for _ in 0..3 {
        eq! { r.stand(goal).await.0.reading, Reading::Waiting };
    }
    eq! { fp().await, before };
}

#[tokio::test]
async fn unchanged_retry_asks_once_and_a_note_never_starts_an_attempt() {
    let r = Rec::new("retry_conditions", 2).await;
    let goal = r.goal("Review").await;
    let task = r.t(goal, "Read the draft").await;
    let machine = r.m("box").await;
    let first = r.end_q(task, machine).await;
    assert!(r.chk(first, Check::Rejected("missing evidence")).await);
    let attempt = async |brief| {
        let new = goals::NewRun {
            brief,
            started_by: goals::StartedBy::Agent,
            tool: Some("claude"),
        };
        sh! { &r.s, |tx| goals::run_queue(tx, task, new).await }
    };
    assert_eq!(attempt("go").await, None);
    assert_eq!(attempt("go").await, None);
    let cards: i64 = q1! { &r.s, "SELECT count(*) FROM goals.todos WHERE task_id = $1 AND state = 'open'", task.0 };
    assert_eq!(cards, 1);
    let second = attempt("Read the new draft").await.unwrap();
    assert_eq!(r.c(machine, "claude").await.run, second);
    eq! { sh! { &r.s, |tx| goals::run_note(tx, second, "Read the new draft").await }, goals::Noted::Left };
    let runs: i64 = q1! { &r.s, "SELECT count(*) FROM goals.runs WHERE task_id = $1", task.0 };
    assert_eq!(runs, 2);
    let open: i64 = q1! { &r.s, "SELECT count(*) FROM goals.todos WHERE task_id = $1 AND state = 'open'", task.0 };
    assert_eq!(open, 0);
}

#[tokio::test]
async fn retry_conditions_follow_the_requested_model_kit_repository_and_access() {
    let r = Rec::new("retry_snapshot", 2).await;
    let goal = r.goal("Draft").await;
    let task = r
        .add(
            goal,
            &[NewTask {
                kind: TaskKind::Code {
                    repo: "draft".into(),
                    base: Some("v1".into()),
                },
                ..new_task("Review", &[])
            }],
        )
        .await[0];
    let machine = r.m("box").await;
    let reject = async || {
        let run = r.end_q(task, machine).await;
        assert!(r.chk(run, Check::Rejected("missing proof")).await);
        assert!(r.q(task, None).await.is_none());
    };
    reject().await;
    r.db.lina_core(&["agent", "set", "alpha", "--model", "revised-model"]);
    reject().await;
    // The vault item set below is queued only on the person's words on the goal that name it (lina#572).
    let words = "Use example for the review.";
    let said = "INSERT INTO talk.messages (uid, source, agent_id, scope, role, speaker, content, content_sha256)
        VALUES (gen_random_uuid()::text, 'agent', 'alpha', 'agent', 'user', 'owner', $1, 'synthetic') RETURNING message_id";
    let message: i64 = sc! { &r.s, "alpha", |tx| Ok(tx.query_one(said, &[&words]).await?.get(0)) };
    let decided = "INSERT INTO goals.decisions (goal_id, agent, sentence, origin, message_id) VALUES ($1, 'alpha', $2, 'person', $3)";
    ex! { &r.s, decided, goal.0, words, message };
    for assignment in [
        "skills = ARRAY['review']",
        "needs = jsonb_set(needs, '{skills}', '\"v2\"')",
        "base = 'v2'",
        "repo = 'revised'",
        "secrets = '[{\"item\":\"example\",\"field\":\"value\",\"env\":\"EXAMPLE\"}]'::jsonb",
    ] {
        ex! { &r.s, &format!("UPDATE goals.tasks SET {assignment} WHERE task_id = $1"), task.0 };
        reject().await;
    }
    let snapshots: i64 = q1! { &r.s, "SELECT count(DISTINCT fingerprint) FROM goals.runs WHERE task_id = $1", task.0 };
    assert_eq!(snapshots, 7);
}

#[derive(Clone, Copy, Debug)]
enum Case {
    Queued,
    Running,
    Checking,
    Unverified,
    Proven,
    Accepted,
    RejectedByCheck,
    RejectedByVerdict,
    Lost,
    Cancelled,
}

#[tokio::test]
async fn each_run_state_either_holds_its_tasks_one_run_or_frees_it() {
    use Case::*;
    let r = Rec::new("work_run_states", 2).await;
    let m = r.m("box").await;
    #[rustfmt::skip]
    let cases = [(Queued, "queued", false), (Running, "running", false), (Checking, "checking", false), (Unverified, "unverified", false), (Proven, "proven", false), (Accepted, "accepted", false), (RejectedByCheck, "rejected", true), (RejectedByVerdict, "rejected", true), (Lost, "rejected", true), (Cancelled, "cancelled", true)];
    for (case, state, frees) in cases {
        let tool = format!("{case:?}");
        let goal = r.goal(&tool).await;
        let mut spec = new_task("one", &[]);
        if matches!(case, Checking) {
            spec.kind = TaskKind::Code {
                repo: "example/chairs".into(),
                base: None,
            };
        }
        let task = r.add(goal, &[spec]).await[0];
        let run = r.q(task, Some(&tool)).await.unwrap();
        if !matches!(case, Queued | Cancelled) {
            let cl = r
                .claim(
                    m,
                    &tool,
                    if matches!(case, Lost) {
                        Duration::ZERO
                    } else {
                        LEASE
                    },
                )
                .await;
            eq! { cl.run, run, "{case:?}" };
            ok! { match case { Lost => r.lost(run).await, Running => true, _ => r.end(run, cl.claim).await }, "{case:?}" };
        }
        let ok_chk = match case {
            Proven => r.chk(run, Check::Proven).await,
            Unverified | Accepted | RejectedByVerdict => {
                r.chk(run, Check::Unverified("unclear")).await
            }
            RejectedByCheck => r.chk(run, Check::Rejected("tests fail")).await,
            Cancelled => {
                sh! { &r.s, |tx| Ok(goals::goal_stop(tx, goal, "pause").await? && goals::goal_resume(tx, goal).await?) }
            }
            _ => true,
        };
        ok! { ok_chk, "{case:?}" };
        if let Accepted | RejectedByVerdict = case {
            let v = if matches!(case, Accepted) {
                Verdict::Accepted
            } else {
                Verdict::Rejected
            };
            ok! { r.verd(run, v, "seen").await, "{case:?}" };
        }
        let revised = goals::NewRun {
            brief: "use the revised plan",
            started_by: goals::StartedBy::Agent,
            tool: Some(&tool),
        };
        let next = sh! { &r.s, |tx| goals::run_queue(tx, task, revised).await };
        eq! { (r.rst(run).await, next.is_some()), (state.into(), frees), "{case:?}" };
        match case {
            Queued => assert_eq!(r.c(m, &tool).await.run, run),
            Running => {
                sh! { &r.s, |tx| goals::goal_stop(tx, goal, "stop").await };
                assert_eq!(r.rst(run).await, "cancelled");
            }
            Checking => {
                goals::verify::one(&r.s, &std::env::temp_dir(), run, None)
                    .await
                    .unwrap();
                assert_eq!(r.rst(run).await, "rejected");
            }
            Unverified => assert!(r.verd(run, Verdict::Accepted, "seen").await),
            Proven | Accepted => assert_eq!(r.tst(task).await, "done"),
            RejectedByCheck | RejectedByVerdict | Lost | Cancelled => {
                assert_eq!(r.rst(next.unwrap()).await, "queued");
            }
        }
    }
}

#[tokio::test]
async fn a_result_closes_its_task_only_while_the_condition_holds() {
    let r = Rec::new("work_evaluate", 2).await;
    let (m, goal) = (r.m("box").await, r.goal("evaluate").await);
    let ts = r
        .add(
            goal,
            &["proven", "lost", "dropped", "parked"].map(|t| new_task(t, &[])),
        )
        .await;
    let (proven, lost, dropped, parked) = (ts[0], ts[1], ts[2], ts[3]);

    let run = r.end_q(proven, m).await;
    let cur = r.s.last_event().await.unwrap();
    ok! { r.chk(run, Check::Proven).await };
    eq! { (r.evs(cur).await.0, r.tst(proven).await), (vec![ev("run", run.0), ev("task", proven.0)], "done".into()) };

    let first = r.q0(lost).await;
    let stale = r.claim(m, "codex", Duration::ZERO).await;
    ok! { r.lost(first).await };
    let second = r.q0(lost).await;
    r.c(m, "codex").await;
    let cur = r.s.last_event().await.unwrap();
    for run in [first, second] {
        ok! { !r.end(run, stale.claim).await };
    }
    ok! { r.evs(cur).await.0.is_empty() };
    eq! { (r.rst(first).await, r.rst(second).await), ("rejected".into(), "running".into()) };

    let run = r.end_q(dropped, m).await;
    ok! { r.chk(run, Check::Unverified("unclear")).await };
    sh! { &r.s, |tx| goals::plan_change(tx, goal, &[], &[(dropped, "not needed")]).await };
    let cur = r.s.last_event().await.unwrap();
    r.verd(run, Verdict::Accepted, "late").await;
    eq! { (r.evs(cur).await.0, r.tst(dropped).await), (vec![ev("run", run.0)], "dropped".into()) };

    let other = r.goal("other").await;
    let opened = open_todo(
        &r.s,
        "alpha",
        new_todo(Some(other), Some(parked), "which colour"),
    )
    .await
    .unwrap();
    r.st(
        goal,
        Reading::Waiting,
        &["run on box: lost", "which colour"],
    )
    .await;
    close_todo(&r.s, opened, Some("red"), EndedBy::Person).await;
    r.st(
        goal,
        Reading::Waiting,
        &["run on box: lost", "to start: parked"],
    )
    .await;
}

#[tokio::test]
async fn a_to_do_of_the_person_stays_open_until_the_person_ends_it() {
    let r = Rec::new("work_person_todos", 2).await;
    set_agents(&r.db, &["beta"]);
    let open = |k: &'static str, what: &'static str, key: Option<&'static str>| {
        open_todo(
            &r.s,
            k,
            NewTodo {
                once_key: key,
                ..new_todo(None, None, what)
            },
        )
    };
    let tables: (bool, bool) = sh! { &r.s, |tx| { let r = tx.query_one("SELECT to_regclass('goals.todos') IS NOT NULL, to_regclass('work.waits') IS NULL", &[]).await?; Ok((r.get(0), r.get(1))) } };
    eq! { tables, (true, true) };
    let (by_beta, by_alpha) = (
        open("beta", "call the bank", Some("bank")).await.unwrap(),
        open("alpha", "buy milk", None).await.unwrap(),
    );
    eq! { open("beta", "call the bank again", Some("bank")).await, None };
    let open_todos = async || -> Vec<(Uuid, String, String, Option<Uuid>)> {
        sh! { &r.s, |tx| Ok(tx.query("SELECT todo_id, keeper, what, goal_id FROM goals.todos WHERE state = 'open' ORDER BY keeper, created_at", &[]).await?.iter().map(|r| (r.get(0), r.get(1), r.get(2), r.get(3))).collect()) }
    };
    eq! { open_todos().await, [(by_alpha.0, "alpha".into(), "buy milk".into(), None), (by_beta.0, "beta".into(), "call the bank".into(), None)] };
    for source in [Source::Evidence, Source::Earlier, Source::ThisTurn(0)] {
        let by_agent =
            r.s.shared(async |tx| {
                goals::todo_close(tx, by_alpha, Some("done"), EndedBy::Agent(source), None).await
            })
            .await;
        ok! { !matches!(by_agent, Ok(true)), "its agent ended it on {source:?}" };
    }
    eq! { open_todos().await.len(), 2 };
    for todo in [by_alpha, by_beta] {
        eq! { sh! { &r.s, |tx| goals::todo_answer(tx, todo, Answer::Text("done")).await }, Answered::Ended(vec![todo]) };
    }
    let ended: Vec<String> = sh! { &r.s, |tx| Ok(tx.query("SELECT ended_by FROM goals.todos WHERE todo_id = ANY ($1) ORDER BY keeper", &[&vec![by_alpha.0, by_beta.0]]).await?.iter().map(|r| r.get(0)).collect()) };
    eq! { ended, ["person", "person"] };
    ok! { open_todos().await.is_empty() };
}

#[tokio::test]
async fn the_store_refuses_a_state_outside_the_table() {
    let r = Rec::new("work_bad_state", 2).await;
    let (task, run) = r.q1(r.goal("guarded").await, "one").await;
    let goal = GoalId(q1! { &r.s, "SELECT goal_id FROM goals.tasks WHERE task_id = $1", task.0 });
    let todo = open_todo(&r.s, "alpha", new_todo(Some(goal), None, "ok?"))
        .await
        .unwrap();
    for (table, col, id) in [
        ("goals", "goal_id", goal.0),
        ("tasks", "task_id", task.0),
        ("runs", "run_id", run.0),
        ("todos", "todo_id", todo.0),
    ] {
        let sql = format!("UPDATE goals.{table} SET state = 'paused' WHERE {col} = $1");
        match r
            .s
            .shared(async |tx| tx.execute(&sql, &[&id]).await.map_err(Into::into))
            .await
        {
            Err(StoreError::Postgres(e)) => {
                eq! { e.code(), Some(&SqlState::CHECK_VIOLATION), "{table}" }
            }
            other => panic!("goals.{table} took paused: {other:?}"),
        }
    }
}

#[tokio::test]
async fn a_silent_machine_s_run_is_held_until_its_hold_is_over() {
    let r = Rec::new("work_hold", 2).await;
    let (first, second, goal) = (r.m("box").await, r.m("spare").await, r.goal("hold").await);
    let ts = r
        .add(goal, &[new_task("one", &[]), new_task("two", &[])])
        .await;
    let (run, cl) = (r.q0(ts[0]).await, r.c(first, "codex").await);
    r.age(run, "1 minute", "20 minutes").await;
    eq! { r.take(second, "codex").await, None };
    r.age(run, "5 hours", "40 minutes").await;
    eq! { r.take(second, "codex").await, None, "hold grew with runtime" };
    ok! { r.end(run, cl.claim).await };

    let (run, cl) = (r.q0(ts[1]).await, r.c(first, "codex").await);
    r.age(run, "30 hours", "13 hours").await;
    let taken = r.take(second, "codex").await.expect("hold is over");
    ne! { taken.run, run };
    eq! { r.one("SELECT state || ' ' || cause FROM goals.runs WHERE run_id = $1", run.0).await, "rejected lost" };
    eq! { r.one("SELECT state || ' ' || node_id FROM goals.runs WHERE run_id = $1", taken.run.0).await, format!("running {}", second.0) };
    ok! { !r.end(run, cl.claim).await };

    let (_, orphan) = r.q1(r.goal("abandoned claim").await, "orphan").await;
    let polling = r.see("online", Os::Linux, "fixture", vec![]).await;
    eq! { r.c(polling, "fixture").await.run, orphan };
    r.age(orphan, "30 hours", "13 hours").await;
    let long_hold = Duration::from_secs(24 * 3600);
    let take = async || sh! { &r.s, |tx| goals::run_take(tx, second, &["fixture".into()], &[], long_hold, LEASE).await };
    ex! { &r.s, "UPDATE public.nodes SET seen_at = now() - interval '14 hours' WHERE node_id = $1", polling.0 };
    eq! { take().await, None, "the disconnected node retains its configured hold" };
    sh! { &r.s, |tx| nodes::machine_seen(tx, polling, &["fixture".into()], &facts(Os::Linux, vec![], 1, 32, 128_000)).await };
    ok! { take().await.is_some(), "the polling node abandoned a claim beyond the 12 hour cap" };
    eq! { r.rst(orphan).await, "rejected" };
}

#[tokio::test]
async fn a_silent_run_is_taken_only_by_a_machine_that_has_the_task_s_needs() {
    let r = Rec::new("work_take_needs", 2).await;
    let first = r.see("mac", Os::Macos, "codex", vec![]).await;
    let linux = r.see("box", Os::Linux, "codex", vec![]).await;
    let second = r.see("spare-mac", Os::Macos, "codex", vec![]).await;
    let goal = r.goal("needs").await;
    let mut on_mac = new_task("one", &[]);
    on_mac.needs = goals::TaskNeeds::own(goals::Needs {
        os: Some(Os::Macos),
        ..Default::default()
    });
    let task = r.add(goal, &[on_mac]).await[0];
    let (run, cl) = (r.q0(task).await, r.c(first, "codex").await);
    r.age(run, "1 minute", "40 minutes").await;
    eq! { (r.take(linux, "codex").await, r.rst(run).await), (None, "running".into()) };
    ok! { sh! { &r.s, |tx| goals::run_renew(tx, run, cl.claim, Duration::ZERO).await } };
    r.age(run, "1 minute", "40 minutes").await;
    let taken = r.take(second, "codex").await.expect("machine with needs");
    eq! { (taken.task, r.rst(run).await), (task, "rejected".into()) };
    ne! { taken.run, run };
}

// lina#1826: an external agent runs only where a goal names it, so a node offering only omo takes no run that names
// no tool, while a node with a plain tool takes it.
#[tokio::test]
async fn a_run_that_names_no_tool_is_never_taken_by_a_node_offering_only_omo() {
    let r = Rec::new("work_take_agent", 2).await;
    let omo = r.see("omo-box", Os::Linux, "omo", vec![]).await;
    let plain = r.see("plain-box", Os::Linux, "fixture", vec![]).await;
    let goal = r.goal("unnamed").await;
    let task = r.add(goal, &[new_task("one", &[])]).await[0];
    let run = r.q0(task).await;
    ex! { &r.s, "UPDATE goals.runs SET tool = NULL WHERE run_id = $1", run.0 };
    eq! { (r.c_opt(omo, "omo", &[], LEASE).await, r.rst(run).await), (None, "queued".into()) };
    eq! { r.c(plain, "fixture").await.run, run };
}

#[tokio::test]
async fn a_quiet_node_moves_only_live_work_once_even_when_stop_races_recovery() {
    let r = Rec::new("work_quiet_node", 2).await;
    let node = r.see("laptop", Os::Macos, "fixture", vec![]).await;
    let other = r.see("linux", Os::Linux, "fixture", vec![]).await;
    let spare = r.see("spare", Os::Macos, "fixture", vec![]).await;
    let goal = r.goal("move").await;
    let mut task = new_task("on mac", &[]);
    task.needs = goals::TaskNeeds::own(goals::Needs {
        os: Some(Os::Macos),
        ..Default::default()
    });
    let task = r.add(goal, &[task]).await[0];
    let run = r.q0(task).await;
    let claim = r.claim(node, "fixture", Duration::ZERO).await;
    let expiry: SystemTime =
        q1! { &r.s, "SELECT lease_until FROM goals.runs WHERE run_id = $1", run.0 };
    let sweep = async |at| sh! { &r.s, |tx| goals::runs_recover_quiet(tx, at, HOLD).await };
    sweep(expiry + HOLD).await;
    eq! { r.rst(run).await, "running" };
    ok! { sh! { &r.s, |tx| goals::run_renew(tx, run, claim.claim, LEASE).await } };
    sweep(expiry + HOLD + Duration::from_secs(1)).await;
    eq! { r.rst(run).await, "running" };
    let seen: SystemTime =
        q1! { &r.s, "SELECT seen_at FROM public.nodes WHERE node_id = $1", node.0 };
    let due = seen + HOLD + LEASE * 2;
    tokio::join!(sweep(due), sweep(due));
    ok! { !r.end(run, claim.claim).await };
    eq! { r.c_opt(other, "fixture", &[], LEASE).await, None };
    let next = r.c(spare, "fixture").await;
    eq! { next.task, task };
    ne! { next.run, run };
    ok! { r.end(next.run, next.claim).await };
    eq! { r.one("SELECT count(*)::text FROM goals.runs WHERE task_id = $1", task.0).await, "2" };
    let decisions = r.item(goal.0, HOLD).await;
    let rows = decisions["goal"]["decisions"].as_array().unwrap();
    eq! { rows.len(), 1 };
    eq! { rows[0]["data"]["quiet_seconds"], (HOLD + LEASE * 2).as_secs() };

    for order in ["stop first", "recover first", "race"] {
        let g = r.goal("stop").await;
        let (t, old) = r.q1(g, "stop").await;
        r.c(node, "fixture").await;
        let stop =
            async || sh! { &r.s, |tx| goals::goal_stop(tx, g, "stopped by the person").await };
        match order {
            "stop first" => {
                ok! { stop().await };
                sweep(due).await;
                eq! { r.one("SELECT count(*)::text FROM goals.runs WHERE task_id = $1", t.0).await, "1" };
            }
            "recover first" => {
                sweep(due).await;
                ok! { !sh! { &r.s, |tx| goals::run_cancel_silent(tx, old, HOLD).await } };
                eq! { r.one("SELECT state FROM goals.runs WHERE task_id = $1 AND attempt = 2", t.0).await, "queued" };
                ok! { stop().await };
            }
            _ => {
                let (stopped, ()) = tokio::join!(stop(), sweep(due));
                ok! { stopped };
            }
        }
        eq! { r.one("SELECT count(*)::text FROM goals.runs WHERE task_id = $1 AND state <> 'cancelled'", t.0).await, "0" };
    }
}

#[tokio::test]
async fn the_person_cancels_only_a_silent_run_and_its_next_attempt_is_queued() {
    let r = Rec::new("work_cancel_silent", 2).await;
    let (task, run) = r.q1(r.goal("cancel").await, "one").await;
    let m = r.see("box", Os::Linux, "codex", vec![]).await;
    let cl = r.claim(m, "codex", Duration::ZERO).await;
    let ss = async |h: Duration| r.item(task.0, h).await["task"]["runs"][0]["silent_since"].clone();
    let cancel = async |h: Duration| sh! { &r.s, |tx| goals::run_cancel_silent(tx, run, h).await };
    eq! { (ss(HOLD).await, cancel(HOLD).await, r.rst(run).await), (Value::Null, false, "running".into()) };
    let seen = r.one("SELECT floor(extract(epoch FROM seen_at))::bigint::text FROM public.nodes WHERE node_id = $1", m.0).await;
    eq! { ss(Duration::ZERO).await.to_string(), seen };
    ok! { cancel(Duration::ZERO).await };
    eq! { r.one("SELECT state || ' ' || cause FROM goals.runs WHERE run_id = $1", run.0).await, "cancelled lost" };
    eq! { r.one("SELECT state || ' ' || started_by FROM goals.runs WHERE task_id = $1 AND attempt = 2", task.0).await, "queued rule" };
    ok! { !r.end(run, cl.claim).await };
}

#[tokio::test]
async fn a_new_goal_stays_not_started_while_judgement_to_dos_are_at_the_ceiling() {
    use Reading::*;
    let r = Rec::new("work_ceiling", 2).await;
    revise_settings(&r.s, &json!({"todos": {"ceiling": 2}})).await;
    let early = r.goal("early").await;
    ok! { sh! { &r.s, |tx| goals::goal_wake(tx, early).await } };
    r.st(early, Running, &["plan"]).await;
    let j = |what: &'static str, held: bool| NewTodo {
        why: "The work waits on it.",
        judgement: true,
        held,
        opened_by: OpenedBy::Agent,
        ..new_todo(None, None, what)
    };
    let shown = open_todo(&r.s, "alpha", j("Which wood?", false))
        .await
        .unwrap();
    let below = r.goal("below").await;
    r.st(below, Running, &["plan"]).await;
    let held = open_todo(&r.s, "alpha", j("Which finish?", true))
        .await
        .unwrap();
    r.st(early, Running, &["plan"]).await;
    let late = r.goal("late").await;
    r.st(late, NotStarted, &[HELD]).await;
    let item = r.item(late.0, LEASE).await;
    eq! { (&item["state"], &item["detail"]), (&json!("not_started"), &json!([HELD])) };
    let busy = r.goal("busy").await;
    r.t(busy, "sand").await;
    r.st(busy, Waiting, &["to start: sand"]).await;
    close_todo(&r.s, shown, Some("oak"), EndedBy::Person).await;
    r.st(late, Running, &["plan"]).await;
    close_todo(&r.s, held, Some("oil"), EndedBy::Person).await;
    revise_settings(&r.s, &json!({"todos": {"ceiling": 1}})).await;
    open_todo(&r.s, "alpha", new_todo(None, None, "Buy the stain"))
        .await
        .unwrap();
    let plain = r.goal("plain").await;
    r.st(plain, Running, &["plan"]).await;
}

#[tokio::test]
async fn a_waiting_run_clears_machine_gpu_and_chosen_tool_for_failover() {
    let r = Rec::new("work_run_waits_reset", 2).await;
    let (one, two, goal) = (
        r.gpu("one", "claude", 0).await,
        r.gpu("two", "codex", 1).await,
        r.goal("failover").await,
    );
    for name in ["one", "two"] {
        sh! { &r.s, |tx| nodes::machine_join(tx, name, &format!("tok-{name}")).await }
            .expect("join gpu node");
    }
    let mut untyped = new_task("untyped", &[]);
    untyped.needs = goals::TaskNeeds::own(goals::Needs {
        gpu_memory: Some(16_000),
        ..Default::default()
    });
    let mut pinned = new_task("explicit", &[]);
    pinned.tool = Some("claude".into());
    let ts = r.add(goal, &[untyped, pinned]).await;

    let run = r.q0(ts[0]).await;
    let cl = r
        .c_opt(one, "claude", &[0], LEASE)
        .await
        .expect("one claims untyped");
    eq! { (cl.run, cl.tool.as_deref(), cl.gpu), (run, Some("claude"), Some(0)) };
    let started = json!({"node":lina_core::VERSION, "setup":goals::runtime::setup(Some("claude"), None, None, None, None)});
    ex! { &r.s, "UPDATE goals.runs SET started_runtime=$2, start_accepted=true WHERE run_id=$1", run.0, started };
    // The wait ends far ahead, so the first claim cannot pass it; the test then moves its end into the past.
    let until = SystemTime::now() + Duration::from_secs(3600);
    ok! { sh! { &r.s, |tx| goals::run_waits(tx, run, cl.claim, until, goals::Wait::Limit).await } };
    let item = r.item(ts[0].0, LEASE).await;
    let row = r.one("SELECT coalesce(tool, '<null>') || ' ' || coalesce(node_id::text, '<null>') || ' ' || coalesce(gpu::text, '<null>') FROM goals.runs WHERE run_id = $1", run.0).await;
    eq! { (&item["task"]["runs"][0]["state"], &item["task"]["runs"][0]["node"], row.as_str()), (&json!("queued"), &Value::Null, "<null> <null> <null>") };
    eq! { r.c_opt(two, "codex", &[1], LEASE).await, None, "not_before not passed" };
    ex! { &r.s, "UPDATE goals.runs SET state_at = now() - interval '1 hour', not_before = now() - interval '1 second', limit_until = now() - interval '1 second' WHERE run_id = $1", run.0 };
    eq! { r.c_opt(two, "codex", &[1], LEASE).await, None, "the reset has passed, and the run is still one's, where its folder is" };
    ex! { &r.s, "UPDATE goals.runs SET not_before = now() - interval '6 minutes', limit_until = now() - interval '6 minutes' WHERE run_id = $1", run.0 };
    let fo = r
        .c_opt(two, "codex", &[1], LEASE)
        .await
        .expect("two claims untyped");
    eq! { (fo.run, fo.tool.as_deref(), fo.gpu), (run, Some("codex"), Some(1)) };

    let er = r.q(ts[1], Some("claude")).await.unwrap();
    let ec = r
        .c_opt(one, "claude", &[0], LEASE)
        .await
        .expect("one claims explicit");
    eq! { ec.run, er };
    ex! { &r.s, "UPDATE goals.runs SET started_runtime=$2, start_accepted=true WHERE run_id=$1", er.0, started };
    ok! { sh! { &r.s, |tx| goals::run_waits(tx, er, ec.claim, SystemTime::now(), goals::Wait::Limit).await } };
    eq! { r.c_opt(two, "codex", &[1], LEASE).await, None, "explicit keeps tool" };
    let res = sh! { &r.s, |tx| {
        tx.execute("UPDATE goals.runs SET not_before = now(), limit_until = now() WHERE run_id = $1", &[&er.0]).await?;
        goals::run_claim(tx, one, &["claude".to_owned()], &[0], LEASE).await
    } }.expect("one reclaims explicit at the exact reset time");
    eq! { (res.run, res.tool.as_deref()), (er, Some("claude")) };
}

#[tokio::test]
async fn a_late_stop_reaches_only_the_replacement_named_in_the_recovery_decision() {
    let r = Rec::new("work_late_stop", 2).await;
    let node = r.see("box", Os::Linux, "lina-engine", vec![]).await;
    for running in [false, true] {
        let goal = r.goal(if running { "claimed" } else { "waiting" }).await;
        let (task, run) = r.q1(goal, "Check the result").await;
        let first = r.claim(node, "lina-engine", Duration::ZERO).await;
        assert_eq!(first.run, run);
        assert!(sh! { &r.s, |tx| goals::run_cancel_silent(tx, run, Duration::ZERO).await });
        let next = RunId(
            sh! { &r.s, |tx| Ok(tx.query_one("SELECT run_id FROM goals.runs WHERE task_id = $1 AND attempt = 2", &[&task.0]).await?.get(0)) },
        );
        let stop = async || sh! { &r.s, |tx| goals::run_cancel(tx, run).await };
        assert!(!stop().await);
        let data = json!({"kind":"node_quiet", "choice":"requeue", "node_id":node.0, "task_id":task.0, "run_id":run.0, "next_run_id":next.0, "quiet_seconds":90});
        sh! { &r.s, |tx| goals::decision_add(tx, goal, goals::Decision {
            origin: goals::Origin::Default, content: goals::Content::Data(&data),
            tier: None, todo: None, message: None, why: None, turn: None,
        }).await };
        if running {
            assert_eq!(r.c(node, "lina-engine").await.run, next);
        }
        assert!(stop().await);
        assert_eq!(
            r.one(
                "SELECT state || ' ' || cause FROM goals.runs WHERE run_id = $1",
                next.0
            )
            .await,
            "cancelled stopped by the person"
        );
        let unrelated = r.q0(task).await;
        assert!(!stop().await);
        assert_eq!(r.rst(unrelated).await, "queued");
        assert_eq!(r.c(node, "lina-engine").await.run, unrelated);
        assert!(!stop().await);
        assert_eq!(r.rst(unrelated).await, "running");
        assert!(sh! { &r.s, |tx| goals::run_cancel(tx, unrelated).await });
    }
}

fn gpu_task(name: &str) -> NewTask {
    let mut task = new_task(name, &[]);
    task.needs = goals::TaskNeeds::own(goals::Needs {
        gpu_memory: Some(8_000),
        ..Default::default()
    });
    task
}

#[tokio::test]
async fn gpu_recovery_waits_for_the_target_card_before_replacing_the_run() {
    let r = Rec::new("gpu_recovery", 2).await;
    let source = r.gpu("source", "codex", 0).await;
    let target = r.gpu("target", "codex", 0).await;
    let goal = r.goal("gpu recovery").await;
    let tasks = r.add(goal, &[gpu_task("lost"), gpu_task("busy")]).await;
    let lost = r.q0(tasks[0]).await;
    assert_eq!(
        r.c_opt(source, "codex", &[0], LEASE).await.unwrap().run,
        lost
    );
    r.q0(tasks[1]).await;
    let busy = r.c_opt(target, "codex", &[0], LEASE).await.unwrap();
    r.age(lost, "30 hours", "13 hours").await;
    let take = async || sh! { &r.s, |tx| goals::run_take(tx, target, &["codex".into()], &[0], HOLD, LEASE).await };
    assert!(take().await.is_none());
    assert_eq!(r.rst(lost).await, "running");
    assert!(r.end(busy.run, busy.claim).await);
    let replacement = take().await.unwrap();
    assert_ne!(replacement.run, lost);
    assert_eq!(replacement.gpu, Some(0));
}

#[tokio::test]
async fn concurrent_claims_cannot_reuse_a_gpu_before_its_run_ends() {
    let r = Rec::new("gpu_claim_race", 2).await;
    let cards = (0..2)
        .map(|index| Gpu {
            index,
            memory: 16_000,
            vendor: Some(nodes::GpuVendor::Nvidia),
        })
        .collect();
    let node = r.see("one", Os::Linux, "codex", cards).await;
    let goal = r.goal("gpu race").await;
    for task in r
        .add(
            goal,
            &[gpu_task("first"), gpu_task("second"), gpu_task("third")],
        )
        .await
    {
        r.q0(task).await;
    }
    let (a, b) = tokio::join!(
        r.c_opt(node, "codex", &[0], LEASE),
        r.c_opt(node, "codex", &[0], LEASE)
    );
    assert_ne!(a.is_some(), b.is_some());
    let first = a.or(b).unwrap();
    assert_eq!(first.gpu, Some(0));
    let second = r.c_opt(node, "codex", &[0, 1], LEASE).await.unwrap();
    assert_ne!(first.run, second.run);
    assert_eq!(second.gpu, Some(1));
    assert!(r.end(first.run, first.claim).await);
    let third = r.c_opt(node, "codex", &[0, 1], LEASE).await.unwrap();
    assert_eq!(third.gpu, Some(0));
}

#[tokio::test]
async fn gpu_vendor_and_memory_needs_match_the_same_gpu_on_single_and_mixed_vendor_nodes() {
    let r = Rec::new("work_gpu_vendor_match", 2).await;
    let mixed = r
        .see(
            "mixed",
            Os::Linux,
            "codex",
            vec![
                Gpu {
                    index: 0,
                    memory: 24_000,
                    vendor: Some(nodes::GpuVendor::Nvidia),
                },
                Gpu {
                    index: 1,
                    memory: 16_000,
                    vendor: Some(nodes::GpuVendor::Amd),
                },
            ],
        )
        .await;
    let legacy = r
        .see(
            "legacy",
            Os::Linux,
            "codex",
            vec![Gpu {
                index: 0,
                memory: 32_000,
                vendor: None,
            }],
        )
        .await;
    let mac = r
        .see(
            "mac",
            Os::Macos,
            "codex",
            vec![Gpu {
                index: 0,
                memory: 64_000,
                vendor: Some(nodes::GpuVendor::Apple),
            }],
        )
        .await;
    let goal = r.goal("gpu-vendor").await;

    let mut amd_fit = new_task("amd-fit", &[]);
    amd_fit.needs = goals::TaskNeeds::own(goals::Needs {
        gpu_memory: Some(8_000),
        gpu_vendor: Some(nodes::GpuVendor::Amd),
        ..Default::default()
    });
    let mut amd_too_big = new_task("amd-too-big", &[]);
    amd_too_big.needs = goals::TaskNeeds::own(goals::Needs {
        gpu_memory: Some(20_000),
        gpu_vendor: Some(nodes::GpuVendor::Amd),
        ..Default::default()
    });
    let mut nvidia_only = new_task("nvidia-only", &[]);
    nvidia_only.needs = goals::TaskNeeds::own(goals::Needs {
        gpu_vendor: Some(nodes::GpuVendor::Nvidia),
        ..Default::default()
    });
    let mut apple_only = new_task("apple-only", &[]);
    apple_only.needs = goals::TaskNeeds::own(goals::Needs {
        gpu_vendor: Some(nodes::GpuVendor::Apple),
        ..Default::default()
    });
    let mut any_vendor = new_task("any-vendor", &[]);
    any_vendor.needs = goals::TaskNeeds::own(goals::Needs {
        gpu_memory: Some(8_000),
        ..Default::default()
    });

    let ts = r
        .add(
            goal,
            &[amd_fit, amd_too_big, nvidia_only, apple_only, any_vendor],
        )
        .await;

    // Task needing AMD >= 8000 MiB is rejected by legacy (no vendor) and mac (Apple), and claims index 1 (AMD) on mixed.
    let run_amd = r.q0(ts[0]).await;
    eq! { r.c_opt(legacy, "codex", &[0], LEASE).await, None };
    eq! { r.c_opt(mac, "codex", &[0], LEASE).await, None };
    let cl_amd = r
        .c_opt(mixed, "codex", &[0, 1], LEASE)
        .await
        .expect("mixed claims amd_fit");
    eq! { (cl_amd.run, cl_amd.gpu), (run_amd, Some(1)) };

    // While AMD index 1 is busy, nvidia_only claims index 0 on mixed.
    let run_nv = r.q0(ts[2]).await;
    let cl_nv = r
        .c_opt(mixed, "codex", &[0], LEASE)
        .await
        .expect("mixed claims nvidia_only");
    eq! { (cl_nv.run, cl_nv.gpu), (run_nv, Some(0)) };
    ok! { r.end(run_amd, cl_amd.claim).await };
    ok! { r.end(run_nv, cl_nv.claim).await };

    // Task needing AMD >= 20000 MiB cannot match mixed's 24000 MiB NVIDIA GPU or 16000 MiB AMD GPU.
    let _run_big = r.q0(ts[1]).await;
    eq! { r.c_opt(mixed, "codex", &[0, 1], LEASE).await, None };
    eq! { r.c_opt(legacy, "codex", &[0], LEASE).await, None };
    eq! { r.item(ts[1].0, LEASE).await["task"]["runs"][0]["no_node"], json!(true) };

    // Task needing Apple GPU claims mac only.
    let run_apple = r.q0(ts[3]).await;
    eq! { r.c_opt(mixed, "codex", &[0, 1], LEASE).await, None };
    let cl_apple = r
        .c_opt(mac, "codex", &[0], LEASE)
        .await
        .expect("mac claims apple_only");
    eq! { (cl_apple.run, cl_apple.gpu), (run_apple, Some(0)) };
    ok! { r.end(run_apple, cl_apple.claim).await };

    // Task needing gpu_memory without gpu_vendor still matches legacy nodes without a vendor field.
    let run_any = r.q0(ts[4]).await;
    let cl_any = r
        .c_opt(legacy, "codex", &[0], LEASE)
        .await
        .expect("legacy claims any_vendor");
    eq! { (cl_any.run, cl_any.gpu), (run_any, Some(0)) };
    ok! { r.end(run_any, cl_any.claim).await };
}

#[tokio::test]
async fn os_only_node_skips_generic_and_mismatched_tasks_and_takes_matching_os_tasks() {
    let r = Rec::new("work_node_os_only", 2).await;
    let mac_only = r.see("mac-only", Os::Macos, "codex", vec![]).await;
    sh! { &r.s, |tx| nodes::machine_join(tx, "mac-only", "tok-mac-only").await }
        .expect("join mac-only");
    sh! { &r.s, |tx| nodes::machine_update(tx, "mac-only", None, None, Some(true), &json!({"kind": "cli"})).await }
        .expect("set os_only on mac-only");

    // A heartbeat with facts.os_only = false must not clear server-side os_only = true.
    let plain_mac_facts = facts(Os::Macos, vec![], 1, 4, 16_000);
    sh! { &r.s, |tx| nodes::machine_seen(tx, mac_only, &["codex".into()], &plain_mac_facts).await };
    let listed = sh! { &r.s, |tx| nodes::machines(tx).await };
    ok! { listed.iter().find(|m| m.name == "mac-only").unwrap().os_only };

    // A node advertising os_only via facts (lina-node --os-only) also restricts itself without server node set.
    let mac_flag = r.see("mac-flag", Os::Macos, "codex", vec![]).await;
    sh! { &r.s, |tx| nodes::machine_join(tx, "mac-flag", "tok-mac-flag").await }
        .expect("join mac-flag");
    let mut flag_facts = facts(Os::Macos, vec![], 1, 4, 16_000);
    flag_facts.os_only = true;
    sh! { &r.s, |tx| nodes::machine_seen(tx, mac_flag, &["codex".into()], &flag_facts).await };

    let goal = r.goal("os-only").await;
    let generic = new_task("generic-work", &[]);
    let mut mac_task = new_task("macos-work", &[]);
    mac_task.needs = goals::TaskNeeds::own(goals::Needs {
        os: Some(Os::Macos),
        ..Default::default()
    });
    let mut linux_task = new_task("linux-work", &[]);
    linux_task.needs = goals::TaskNeeds::own(goals::Needs {
        os: Some(Os::Linux),
        ..Default::default()
    });
    let ts = r.add(goal, &[generic, mac_task, linux_task]).await;

    // With only os_only nodes alive, a generic task is skipped and reports no_node.
    let run_generic = r.q0(ts[0]).await;
    eq! { r.c_opt(mac_only, "codex", &[], LEASE).await, None };
    eq! { r.c_opt(mac_flag, "codex", &[], LEASE).await, None };
    eq! { r.item(ts[0].0, LEASE).await["task"]["runs"][0]["no_node"], json!(true) };

    // A mismatched OS task (linux) is rejected by macOS os_only nodes.
    let run_linux = r.q0(ts[2]).await;
    eq! { r.c_opt(mac_only, "codex", &[], LEASE).await, None };
    eq! { r.c_opt(mac_flag, "codex", &[], LEASE).await, None };

    // A matching OS task (macos) is claimed by an os_only macOS node.
    let run_mac = r.q0(ts[1]).await;
    let cl_mac = r
        .c_opt(mac_only, "codex", &[], LEASE)
        .await
        .expect("mac-only claims macos task");
    eq! { cl_mac.run, run_mac };
    ok! { r.end(run_mac, cl_mac.claim).await };

    // An unrestricted Linux node claims generic and linux tasks, and silent generic runs are not taken by os_only nodes.
    let linux_general = r.see("linux-general", Os::Linux, "codex", vec![]).await;
    sh! { &r.s, |tx| nodes::machine_join(tx, "linux-general", "tok-linux-general").await }
        .expect("join linux-general");
    eq! { r.item(ts[0].0, LEASE).await["task"]["runs"][0]["no_node"], json!(false) };
    let cl_generic = r
        .c_opt(linux_general, "codex", &[], LEASE)
        .await
        .expect("linux-general claims generic task");
    eq! { cl_generic.run, run_generic };

    // Even if linux-general goes silent with an expired lease, os_only nodes must not take over the generic run.
    ex! { &r.s, "UPDATE goals.runs SET lease_until = now() - interval '2 hours' WHERE run_id = $1", run_generic.0 };
    ex! { &r.s, "UPDATE public.nodes SET seen_at = now() - interval '2 hours' WHERE node_id = $1", linux_general.0 };
    let taken =
        sh! { &r.s, |tx| goals::run_take(tx, mac_only, &["codex".into()], &[], HOLD, LEASE).await };
    eq! { taken, None };

    ok! { r.end(run_generic, cl_generic.claim).await };
    let cl_linux = r
        .c_opt(linux_general, "codex", &[], LEASE)
        .await
        .expect("linux-general claims linux task");
    eq! { cl_linux.run, run_linux };
    ok! { r.end(run_linux, cl_linux.claim).await };
}

#[tokio::test]
async fn notices_owed_uses_goal_title_skips_active_turn_and_falls_back_to_owner_words() {
    use lina_core::talk::{self, Notice, Reference};

    let r = Rec::new("notices_owed_split", 2).await;
    let busy_goal = r.goal("Busy goal").await;
    let idle_goal = r.goal("Idle goal").await;
    let busy_conv: Uuid =
        q1! { &r.s, "SELECT conversation_id FROM goals.goals WHERE goal_id = $1", busy_goal.0 };
    let app_conv = Uuid::new_v4();
    let data = json!({"machine": "box", "tools": []});
    let (busy_notice, idle_notice, plain_notice) = sc! { &r.s, "alpha", |tx| {
        tx.execute("INSERT INTO talk.turns (turn_id, agent_id, conversation_id, state, model, reasoning_effort) VALUES ($1, 'alpha', $2, 'running', 'm', 'low')", &[&Uuid::new_v4(), &busy_conv]).await?;
        tx.execute("INSERT INTO talk.conversations (conversation_id, agent_id, kind, system_prompt, prompt_rules) VALUES ($1, 'alpha', 'app', '', '[]'::jsonb)", &[&app_conv]).await?;
        tx.execute("INSERT INTO talk.messages (uid, source, agent_id, session_id, conversation_id, role, speaker, scope, content, content_sha256, ts) VALUES ('u1', 'app', 'alpha', $1, $1, 'user', 'owner', 'agent', 'Last words', 'sha', now())", &[&app_conv.to_string()]).await?;
        Ok((
            talk::notice_add(tx, &r.agent, Notice::ToolFailing(&data), Some(busy_goal.0)).await?,
            talk::notice_add(tx, &r.agent, Notice::ToolFailing(&data), Some(idle_goal.0)).await?,
            talk::notice_add(tx, &r.agent, Notice::ToolFailing(&data), None).await?,
        ))
    }};

    let mut owed = sc! { &r.s, "alpha", |tx| talk::notices_owed(tx, &r.agent).await };
    owed.sort_by_key(|n| n.notice.0);
    let mut got: Vec<_> = owed.into_iter().map(|n| (n.notice, n.reference)).collect();
    let mut expected = vec![
        (idle_notice, Reference::Title("Idle goal".into())),
        (plain_notice, Reference::Words("Last words".into())),
    ];
    expected.sort_by_key(|(id, _)| id.0);
    eq! { got, expected };
    let second = sc! { &r.s, "alpha", |tx| talk::notices_owed(tx, &r.agent).await };
    assert!(second.is_empty());

    sc! { &r.s, "alpha", |tx| {
        tx.execute("UPDATE talk.turns SET state = 'complete' WHERE conversation_id = $1", &[&busy_conv]).await?;
        Ok(())
    }};
    got = sc! { &r.s, "alpha", |tx| talk::notices_owed(tx, &r.agent).await }
        .into_iter()
        .map(|n| (n.notice, n.reference))
        .collect();
    eq! { got, vec![(busy_notice, Reference::Title("Busy goal".into()))] };
}

#[tokio::test]
async fn pause_confirmation_covers_every_run_kind_and_ignores_stale_generations() {
    let r = Rec::new("pause_all_kinds", 2).await;
    let node_a = r.m("node-a").await;
    let node_b = r.m("node-b").await;
    let t0 = SystemTime::UNIX_EPOCH + Duration::from_secs(1_760_000_000);
    let t1 = t0 + Duration::from_secs(15);
    let t2 = t0 + Duration::from_secs(45);
    let t3 = t0 + Duration::from_secs(60);
    let secs = |t: SystemTime| {
        i64::try_from(t.duration_since(SystemTime::UNIX_EPOCH).unwrap().as_secs()).unwrap()
    };

    for tool in ["lina-engine", "claude", "codex", "shell", "omo"] {
        let goal = r.goal(&format!("Pause {tool}")).await;
        let task = r.t(goal, &format!("Run {tool}")).await;
        let run = sh! { &r.s, |tx| {
            tx.execute("UPDATE goals.tasks SET tool = $2 WHERE task_id = $1", &[&task.0, &tool]).await?;
            Ok(goals::run_queue(tx, task, goals::NewRun { brief: "work", started_by: goals::StartedBy::Plan, tool: Some(tool) }).await?.unwrap())
        }};
        let claim1 = r.c(node_a, tool).await;
        assert_eq!(claim1.run, run);
        // Simulate a fake node accepting gen 1, then waiting/requeuing so gen 2 claims the same run.
        let offer = json!({"node": lina_core::VERSION, "setup": "s", "tracks_exit": true});
        let started = json!({"node": lina_core::VERSION, "setup": "s"});
        sh! { &r.s, |tx| {
            tx.execute(
                "UPDATE goals.runs SET runtime_offer = $2, started_runtime = $3, start_accepted = true
                 WHERE run_id = $1",
                &[&run.0, &offer, &started],
            ).await?;
            assert!(goals::run_waits(tx, run, claim1.claim, t0, goals::Wait::Unstarted("retry")).await?);
            Ok(())
        }};
        let claim2 = r.c(node_a, tool).await;
        assert_eq!(claim2.run, run);
        let gen2: i64 = sh! { &r.s, |tx| {
            tx.execute(
                "UPDATE goals.runs SET runtime_offer = $2, started_runtime = $3, start_accepted = true
                 WHERE run_id = $1",
                &[&run.0, &offer, &started],
            ).await?;
            Ok(tx.query_one("SELECT claim_generation FROM goals.runs WHERE run_id = $1", &[&run.0]).await?.get(0))
        }};
        eq! { gen2, 2, "{tool}" };

        assert!(sh! { &r.s, |tx| goals::goal_stop_at(tx, goal, "owner paused", Some(t0)).await });
        let pending = sh! { &r.s, |tx| goals::goal_pause(tx, goal).await }.unwrap();
        eq! {
            pending,
            goals::PauseStatus {
                wanted: "stopped".into(),
                observed: "running".into(),
                done: false,
                pending_runs: 1,
                untracked_runs: 0,
            },
            "{tool}"
        };
        let task_item = r.item(task.0, HOLD).await;
        eq! {
            task_item["task"]["runs"][0]["pause"],
            json!({
                "wanted": "stopped",
                "observed": "running",
                "claim_generation": 2,
                "done": false,
                "requested_at": secs(t0),
                "confirmed_at": null,
            }),
            "{tool}"
        };
        eq! { task_item["task"]["runs"][0]["exit_confirmed"], json!(false), "{tool}" };
        let goal_item = r.item(goal.0, HOLD).await;
        eq! {
            goal_item["goal"]["pause"],
            json!({
                "wanted": "stopped",
                "observed": "running",
                "done": false,
                "pending_runs": 1,
                "untracked_runs": 0,
            }),
            "{tool}"
        };

        // Late confirmation from gen 1 or from another node changes nothing and emits no event.
        let cursor = r.s.last_event().await.unwrap();
        let hash1 = goals::resume::hash(claim1.claim.0.as_bytes());
        let hash2 = goals::resume::hash(claim2.claim.0.as_bytes());
        sh! { &r.s, |tx| {
            goals::confirm_exit_at(tx, node_a, run, &hash1, Some(t1)).await?;
            goals::confirm_exit_at(tx, node_b, run, &hash2, Some(t1)).await?;
            Ok(())
        }};
        eq! { r.s.last_event().await.unwrap(), cursor, "{tool}" };
        let still = sh! { &r.s, |tx| goals::goal_pause(tx, goal).await }.unwrap();
        eq! { still.done, false, "{tool}" };
        eq! { r.item(task.0, HOLD).await["task"]["runs"][0]["pause"]["confirmed_at"], Value::Null, "{tool}" };

        // Matching confirmation from gen 2 on the assigned node completes the pause.
        sh! { &r.s, |tx| goals::confirm_exit_at(tx, node_a, run, &hash2, Some(t2)).await };
        let confirmed = sh! { &r.s, |tx| goals::goal_pause(tx, goal).await }.unwrap();
        eq! {
            confirmed,
            goals::PauseStatus {
                wanted: "stopped".into(),
                observed: "stopped".into(),
                done: true,
                pending_runs: 0,
                untracked_runs: 0,
            },
            "{tool}"
        };
        let done_item = r.item(task.0, HOLD).await;
        eq! {
            done_item["task"]["runs"][0]["pause"],
            json!({
                "wanted": "stopped",
                "observed": "stopped",
                "claim_generation": 2,
                "done": true,
                "requested_at": secs(t0),
                "confirmed_at": secs(t2),
            }),
            "{tool}"
        };
        eq! { done_item["task"]["runs"][0]["exit_confirmed"], json!(true), "{tool}" };

        // Duplicate late confirmation emits no event and keeps the original confirmed_at.
        let done_cursor = r.s.last_event().await.unwrap();
        sh! { &r.s, |tx| goals::confirm_exit_at(tx, node_a, run, &hash2, Some(t3)).await };
        eq! { r.s.last_event().await.unwrap(), done_cursor, "{tool}" };
        eq! {
            r.item(task.0, HOLD).await["task"]["runs"][0]["pause"]["confirmed_at"],
            json!(secs(t2)),
            "{tool}"
        };
    }
}

#[tokio::test]
async fn pause_confirmation_covers_queued_untracked_pre_exited_linked_and_legacy_rows() {
    let r = Rec::new("pause_edge_cases", 2).await;
    let node = r.m("node").await;
    let t0 = SystemTime::UNIX_EPOCH + Duration::from_secs(1_760_001_000);
    let t1 = t0 + Duration::from_secs(20);
    let secs = |t: SystemTime| {
        i64::try_from(t.duration_since(SystemTime::UNIX_EPOCH).unwrap().as_secs()).unwrap()
    };

    // 1. Queued run (never started): confirmed stopped immediately; exit_confirmed stays null.
    let g_queued = r.goal("Queued").await;
    let (t_queued, _) = r.q1(g_queued, "wait").await;
    assert!(sh! { &r.s, |tx| goals::goal_stop_at(tx, g_queued, "pause", Some(t0)).await });
    let q_item = r.item(t_queued.0, HOLD).await;
    eq! {
        q_item["task"]["runs"][0]["pause"],
        json!({"wanted": "stopped", "observed": "stopped", "claim_generation": 0, "done": true, "requested_at": secs(t0), "confirmed_at": secs(t0)})
    };
    assert!(q_item["task"]["runs"][0]["exit_confirmed"].is_null());
    eq! { sh! { &r.s, |tx| goals::goal_pause(tx, g_queued).await }.unwrap().done, true };

    // 2. Offered run whose start was never accepted: confirmed stopped immediately.
    let g_offer = r.goal("Offered").await;
    let (t_offer, r_offer) = r.q1(g_offer, "offer").await;
    r.c(node, "codex").await;
    sh! { &r.s, |tx| {
        tx.execute("UPDATE goals.runs SET runtime_offer = '{\"node\":\"1\",\"setup\":\"s\",\"tracks_exit\":true}'::jsonb WHERE run_id = $1", &[&r_offer.0]).await?;
        Ok(())
    }};
    assert!(sh! { &r.s, |tx| goals::goal_stop_at(tx, g_offer, "pause", Some(t0)).await });
    eq! { r.item(t_offer.0, HOLD).await["task"]["runs"][0]["pause"]["done"], json!(true) };
    assert!(r.item(t_offer.0, HOLD).await["task"]["runs"][0]["exit_confirmed"].is_null());

    // 3. Exit receipt arrived before stop: confirmed stopped immediately.
    let g_pre = r.goal("PreExited").await;
    let (t_pre, r_pre) = r.q1(g_pre, "pre").await;
    let c_pre = r.c(node, "codex").await;
    let h_pre = goals::resume::hash(c_pre.claim.0.as_bytes());
    sh! { &r.s, |tx| {
        tx.execute(
            "UPDATE goals.runs SET runtime_offer = '{\"node\":\"1\",\"setup\":\"s\",\"tracks_exit\":true}'::jsonb,
                started_runtime = '{\"node\":\"1\",\"setup\":\"s\"}'::jsonb, start_accepted = true
             WHERE run_id = $1",
            &[&r_pre.0],
        ).await?;
        goals::confirm_exit_at(tx, node, r_pre, &h_pre, Some(t0)).await?;
        Ok(())
    }};
    assert!(sh! { &r.s, |tx| goals::goal_stop_at(tx, g_pre, "pause", Some(t1)).await });
    eq! { r.item(t_pre.0, HOLD).await["task"]["runs"][0]["pause"]["observed"], json!("stopped") };
    eq! { r.item(t_pre.0, HOLD).await["task"]["runs"][0]["pause"]["done"], json!(true) };
    eq! { r.item(t_pre.0, HOLD).await["task"]["runs"][0]["pause"]["confirmed_at"], json!(secs(t1)) };
    eq! { r.item(t_pre.0, HOLD).await["task"]["runs"][0]["exit_confirmed"], json!(true) };

    // 4. Legacy non-tracking node: observed is unknown and never reports done.
    let g_untracked = r.goal("Untracked").await;
    let (t_untracked, r_untracked) = r.q1(g_untracked, "legacy").await;
    let c_untracked = r.c(node, "codex").await;
    let h_untracked = goals::resume::hash(c_untracked.claim.0.as_bytes());
    sh! { &r.s, |tx| {
        tx.execute(
            "UPDATE goals.runs SET runtime_offer = '{\"node\":\"1\",\"setup\":\"s\",\"tracks_exit\":false}'::jsonb,
                started_runtime = '{\"node\":\"1\",\"setup\":\"s\"}'::jsonb, start_accepted = true
             WHERE run_id = $1",
            &[&r_untracked.0],
        ).await?;
        Ok(())
    }};
    assert!(sh! { &r.s, |tx| goals::goal_stop_at(tx, g_untracked, "pause", Some(t0)).await });
    sh! { &r.s, |tx| goals::confirm_exit_at(tx, node, r_untracked, &h_untracked, Some(t1)).await };
    eq! { r.item(t_untracked.0, HOLD).await["task"]["runs"][0]["pause"]["observed"], json!("unknown") };
    eq! { r.item(t_untracked.0, HOLD).await["task"]["runs"][0]["pause"]["done"], json!(false) };
    eq! {
        sh! { &r.s, |tx| goals::goal_pause(tx, g_untracked).await }.unwrap(),
        goals::PauseStatus { wanted: "stopped".into(), observed: "unknown".into(), done: false, pending_runs: 0, untracked_runs: 1 }
    };

    // 5. Linked sub-goal holds parent pause open until the sub-goal's tracked run exits.
    let parent = r.goal("Parent").await;
    let parent_task = r.t(parent, "Delegated").await;
    let child = r.goal("Child").await;
    let (child_task, child_run) = r.q1(child, "Sub work").await;
    let c_child = r.c(node, "codex").await;
    let h_child = goals::resume::hash(c_child.claim.0.as_bytes());
    sh! { &r.s, |tx| {
        tx.execute("UPDATE goals.goals SET task_id = $2 WHERE goal_id = $1", &[&child.0, &parent_task.0]).await?;
        tx.execute(
            "UPDATE goals.runs SET runtime_offer = '{\"node\":\"1\",\"setup\":\"s\",\"tracks_exit\":true}'::jsonb,
                started_runtime = '{\"node\":\"1\",\"setup\":\"s\"}'::jsonb, start_accepted = true
             WHERE run_id = $1",
            &[&child_run.0],
        ).await?;
        Ok(())
    }};
    assert!(sh! { &r.s, |tx| goals::goal_stop_at(tx, parent, "pause", Some(t0)).await });
    eq! {
        sh! { &r.s, |tx| goals::goal_pause(tx, parent).await }.unwrap(),
        goals::PauseStatus { wanted: "stopped".into(), observed: "running".into(), done: false, pending_runs: 1, untracked_runs: 0 }
    };
    sh! { &r.s, |tx| goals::confirm_exit_at(tx, node, child_run, &h_child, Some(t1)).await };
    eq! { sh! { &r.s, |tx| goals::goal_pause(tx, parent).await }.unwrap().done, true };
    eq! { r.item(child_task.0, HOLD).await["task"]["runs"][0]["pause"]["done"], json!(true) };

    // 6. Pre-0350 cancelled row awaiting exit keeps pause_* null while goal_pause stays honest.
    let g_legacy = r.goal("Pre0350").await;
    let (_, r_legacy) = r.q1(g_legacy, "old").await;
    let c_legacy = r.c(node, "codex").await;
    let h_legacy = goals::resume::hash(c_legacy.claim.0.as_bytes());
    sh! { &r.s, |tx| {
        tx.execute("UPDATE goals.goals SET state = 'stopped', state_why = 'old', state_at = $2 WHERE goal_id = $1", &[&g_legacy.0, &t0]).await?;
        tx.execute(
            "UPDATE goals.runs SET state = 'cancelled', claim = NULL, lease_until = NULL,
                exit_confirmed = false, exit_claim_hash = $2
             WHERE run_id = $1",
            &[&r_legacy.0, &h_legacy],
        ).await?;
        Ok(())
    }};
    eq! {
        sh! { &r.s, |tx| goals::goal_pause(tx, g_legacy).await }.unwrap(),
        goals::PauseStatus { wanted: "stopped".into(), observed: "running".into(), done: false, pending_runs: 1, untracked_runs: 0 }
    };
    sh! { &r.s, |tx| goals::confirm_exit_at(tx, node, r_legacy, &h_legacy, Some(t1)).await };
    eq! { sh! { &r.s, |tx| goals::goal_pause(tx, g_legacy).await }.unwrap().done, true };
}

#[tokio::test]
async fn a_goal_turn_starts_from_the_handed_digest_replays_no_earlier_turns_and_is_never_compressed()
 {
    use std::fs;
    use std::os::unix::fs::PermissionsExt as _;
    use std::sync::Arc;

    use lina_core::talk::{TestServices, Turn, presend, test_engine, test_run_turn};
    use tokio::sync::mpsc;

    let r = Rec::new("goal_mode_digest", 2).await;
    let goal = r.goal("Digest mode goal").await;
    let conv: Uuid =
        q1! { &r.s, "SELECT conversation_id FROM goals.goals WHERE goal_id = $1", goal.0 };
    let prev_turn = Uuid::new_v4();
    let turn_id = Uuid::new_v4();
    let msg_uid = format!("agent:alpha:{}", turn_id.simple());
    let handed = "[LINA goal] 2026-12-21 12:00 UTC\n\nHANDED_DIGEST_SENTINEL";
    let (owner, conn) = tokio_postgres::connect(&r.db.owner_dsn(), tokio_postgres::NoTls)
        .await
        .unwrap();
    tokio::spawn(conn);
    owner
        .execute(
            "UPDATE world.agents SET model = 'test-model', reasoning_effort = 'medium', timezone = 'UTC', context_window = 32000 WHERE agent_id = 'alpha'",
            &[],
        )
        .await
        .unwrap();
    owner
        .execute(
            "UPDATE talk.conversations SET stale = true, summary = 'OLD_SUMMARY_SENTINEL' WHERE conversation_id = $1",
            &[&conv],
        )
        .await
        .unwrap();
    owner
        .execute(
            "INSERT INTO talk.turns (turn_id, agent_id, conversation_id, state, model, reasoning_effort, usage, ended_at)
             VALUES ($1, 'alpha', $2, 'complete', 'test-model', 'medium', '{\"prompt_tokens\": 30000}'::jsonb, now())",
            &[&prev_turn, &conv],
        )
        .await
        .unwrap();
    owner
        .execute(
            "INSERT INTO talk.messages (uid, source, agent_id, session_id, conversation_id, turn_id, role, speaker, scope, content, content_sha256, ts)
             VALUES ($1, 'agent', 'alpha', $2, $2, $3, 'user', 'owner', 'agent', 'EARLIER_TURN_SENTINEL', 'sha-prev', now())",
            &[&format!("agent:alpha:{}", prev_turn.simple()), &conv.to_string(), &prev_turn],
        )
        .await
        .unwrap();
    owner
        .execute(
            "INSERT INTO talk.session_lines (agent_id, conversation_id, seq, line)
             VALUES ('alpha', $1, 1, $2)",
            &[
                &conv,
                &json!({"type": "message", "id": "u0", "message": {"role": "user", "content": [{"type": "text", "text": "REPLAYED_LINE_SENTINEL"}]}}).to_string(),
            ],
        )
        .await
        .unwrap();
    owner
        .execute(
            "INSERT INTO talk.turns (turn_id, agent_id, conversation_id, state, model, reasoning_effort)
             VALUES ($1, 'alpha', $2, 'queued', 'test-model', 'medium')",
            &[&turn_id, &conv],
        )
        .await
        .unwrap();
    owner
        .execute(
            "INSERT INTO talk.messages (uid, source, agent_id, session_id, conversation_id, turn_id, role, speaker, scope, content, content_sha256, ts, native)
             VALUES ($1, 'agent', 'alpha', $2, $2, $3, 'user', 'gateway', 'agent', 'STALE_ROW_DIGEST_SENTINEL', 'sha-cur', now(), '{\"note\": {}, \"digest\": {\"bytes\": 25}}'::jsonb)",
            &[&msg_uid, &conv.to_string(), &turn_id],
        )
        .await
        .unwrap();

    let dir = std::env::temp_dir().join(format!("lina-goal-mode-{}", Uuid::new_v4()));
    let home = dir.join("home");
    fs::create_dir_all(&home).unwrap();
    let log = dir.join("frames.jsonl");
    let script = dir.join("engine.py");
    fs::write(
        &script,
        format!(
            r#"#!/usr/bin/env python3
import json, sys
log = open({log:?}, "a", encoding="utf-8")
def emit(obj):
    sys.stdout.write(json.dumps(obj) + "\n")
    sys.stdout.flush()
emit({{"type": "hello", "version": 1}})
for raw in sys.stdin:
    frame = json.loads(raw)
    log.write(json.dumps(frame) + "\n")
    log.flush()
    if frame.get("type") == "say":
        emit({{"type": "settled", "says": 1, "outcome": "completed"}})
        break
"#,
            log = log.display().to_string()
        ),
    )
    .unwrap();
    let mut perms = fs::metadata(&script).unwrap().permissions();
    perms.set_mode(0o755);
    fs::set_permissions(&script, perms).unwrap();

    let svc = TestServices::new(r.s.clone(), home.clone(), Arc::new(presend::Disabled));
    let engine = test_engine(script, home);
    let turn = Turn::test_new(
        r.agent.clone(),
        conv,
        turn_id,
        msg_uid,
        handed.to_owned(),
        false,
    )
    .test_with_goal_digest(handed.to_owned());
    let (tx, _rx) = mpsc::unbounded_channel();
    test_run_turn(&svc, &engine, turn, tx, std::future::pending()).await;

    let frames: Vec<Value> = fs::read_to_string(&log)
        .unwrap()
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    let _ = fs::remove_dir_all(&dir);

    assert!(
        frames.iter().all(|f| f["type"] != "line"),
        "goal turn replayed session lines: {frames:?}"
    );
    let open = frames
        .iter()
        .find(|f| f["type"] == "open")
        .expect("open frame");
    assert!(
        open.get("compaction").is_none() || open["compaction"] == json!(false),
        "unexpected compaction in open frame: {open}"
    );
    let say = frames
        .iter()
        .find(|f| f["type"] == "say")
        .expect("say frame");
    let say_text = say["text"].as_str().unwrap();
    assert!(say_text.starts_with(handed), "say.text={say_text:?}");
    for forbidden in [
        "EARLIER_TURN_SENTINEL",
        "REPLAYED_LINE_SENTINEL",
        "OLD_SUMMARY_SENTINEL",
        "STALE_ROW_DIGEST_SENTINEL",
    ] {
        assert!(
            !say_text.contains(forbidden),
            "unexpected {forbidden} in {say_text:?}"
        );
    }

    let row = owner
        .query_one(
            "SELECT stale, summary, cardinality(compacted_at) FROM talk.conversations WHERE conversation_id = $1",
            &[&conv],
        )
        .await
        .unwrap();
    assert!(row.get::<_, bool>(0), "goal turn cleared stale");
    assert_eq!(
        row.get::<_, Option<String>>(1).as_deref(),
        Some("OLD_SUMMARY_SENTINEL")
    );
    assert_eq!(row.get::<_, Option<i32>>(2).unwrap_or(0), 0);
    let lines: i64 = owner
        .query_one(
            "SELECT count(*) FROM talk.session_lines WHERE conversation_id = $1",
            &[&conv],
        )
        .await
        .unwrap()
        .get(0);
    assert_eq!(lines, 1);
    let summaries: i64 = owner
        .query_one(
            "SELECT count(*) FROM public.model_calls WHERE conversation_id = $1 AND purpose = 'summary'",
            &[&conv],
        )
        .await
        .unwrap()
        .get(0);
    assert_eq!(summaries, 0);
}
