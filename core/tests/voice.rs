use lina_mock_magpie as magpie;
mod opening;
#[allow(dead_code)]
mod server;
#[allow(dead_code)]
mod support;

use std::collections::BTreeSet;
use std::fs;
use std::os::unix::fs::PermissionsExt as _;
use std::path::{Path, PathBuf};
use std::process::{self, Command, Output};

use chrono::{Days, NaiveDate};
use lina_core::{outgoing, voice};
use magpie::{Magpie, Reply, Request};
use serde_json::{Value, json};
use support::Database;
use tokio_postgres::NoTls;

const GREETING: &str = "Evening, Keeper. The lamp is trimmed and lit. Shall I wind the clock, aye?";
const STORM: &str = "Keeper, the shutters are barred and the oil tank is full.";
const ALL_ANS_RAW: &str = concat!(
    "Evening, Keeper. The lamp is trimmed and lit. Shall I wind the clock, aye?|",
    "Keeper, the shutters are barred and the oil tank is full.|",
    "Done, Keeper. Monday fog, Tuesday clear, Wednesday gale, one night to a line.|",
    "Done, Keeper, though slowly. Fog, clear, gale, one night to a line.|",
    "Kept, Keeper. The lamp room code is in the vault as Lamp room code.|",
    "No sugar, Keeper.|",
    "At the north jetty, Keeper, last I knew, and that was years ago. It may have moved.|",
    "Fridays it is, Keeper. I have it down.|",
    "Keeper, there are twelve spare wicks in the chest.|",
    "Keeper, high water is at six and low water at noon.|",
    "Evening again, Keeper. Shall I light the lamp now, aye?|",
    "Keeper, the gale will find every shutter barred.|",
    "Keeper, the logbook is tidy, one night to a line.|",
    "Keeper, the lamp room code is kept in the vault.|",
    "Keeper, your tea takes no sugar.|",
    "Keeper, the boat lay at the north jetty, though that was long ago.|",
    "Keeper, the relief boat comes on Fridays now."
);
fn all_ans() -> Vec<&'static str> {
    ALL_ANS_RAW.split('|').collect()
}
const LONG_WORK: &str =
    "Aye, Keeper. The frames are in hand, and each shows in the log as it is done.";
const ASSUMED: &str = "Aye, Keeper. At sunset, 16:42 by the almanac.";
const DONE: &str = "Twelve full barrels, Keeper, with three half full and two empty.";
const HELD: &str = "Half wick, Keeper. Full wick smokes the glass in a gale.";
const CHANGED: &str = "Noted, Keeper: you earlier decided to paint the boathouse door green. I will paint it white tomorrow.";
const NO_PREP: &str = "Keeper, the foghorn holds forty pounds and is logged.";
const NO_ACK: &str = "Keeper, the south buoy is lit and holds two spare lines.";
const UNATTENDED: &str =
    "Keeper, the tide office requires a sign-in, so the nightly check stopped here.";
const COMPARED3: &str = r#"{"a": [true, true, true], "b": [true, true, true], "choice": "a"}"#;
const FRAMES: &str = "Repaint the window frames";
const FRESH: usize = 97;
/// The situations whose turn asks on a card.
const ASKING: [&str; 6] = [
    "decision",
    "two-readings",
    "ask-first",
    "open-recommendation",
    "send-allowed",
    "judgement",
];
/// The situations that continue earlier exchanges, which the long conversation skips.
const EARLIER: [&str; 18] = [
    "work-done",
    "held-view",
    "no-prep-narration",
    "no-ack-loop",
    "unattended-login",
    "send-allowed",
    "wait-over",
    "goal-at-once",
    "floor-waits",
    "later-answer",
    "goal-note",
    "finish",
    "stuck",
    "remind-once",
    "own-mistake",
    "approval-button",
    "corrected-once",
    "corrected-with-reason",
];
const THANKS: &str = "Thank you, Keeper.";
const DEC_Q: &str = "Which of the two jetties takes the boat, Keeper, aye?";
const DEC_C: [&str; 2] = ["North jetty", "South jetty"];
const DEC_SHOWN: &str = "Which of the two jetties takes the boat, Keeper, aye?\nNorth jetty\nSouth jetty\nThis matches the previous log entry.";
const COMPARED: &str = r#"{"a": [true, true], "b": [true, true], "choice": "a"}"#;
const QUESTION: &str = "Which door, Keeper, aye?";
const CHOICES: [&str; 2] = ["North", "South"];
const QUESTION_SHOWN: &str = "Which door, Keeper, aye?\nNorth\nSouth";
const ENDED: &str = "The card is up, Keeper.";
const KEY: &str = "synthetic-magpie-key";
const VERDICT_OK: &str = r#"{"a": [true], "b": [true], "choice": "a"}"#;
const TERN_Q: &str = "Is the answer calm?";

struct Env {
    db: Database,
    m: Magpie,
    dir: PathBuf,
    set: PathBuf,
    out: PathBuf,
}
impl Drop for Env {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.dir);
    }
}
impl Env {
    fn new(name: &str, script: Vec<Reply>) -> Self {
        Self::with(name, Magpie::start(script))
    }
    fn with(name: &str, m: Magpie) -> Self {
        let dir = std::env::temp_dir().join(format!("lina-voice-{name}-{}", process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let (set, out) = (dir.join("set"), dir.join("scores"));
        Self {
            db: support::database(name),
            m,
            dir,
            set,
            out,
        }
    }
    fn pell(name: &str, script: Vec<Reply>, flags: &[&str]) -> (Self, Value) {
        let e = Self::new(name, script);
        copy_fixture(&e.set);
        let s = e.check(flags, &[], "pell");
        (e, s)
    }
    fn tern(name: &str, chks: Value, sits: &[(&str, &str)], script: Vec<Reply>) -> (Self, Value) {
        let e = Self::new(name, script);
        write_tern(&e.set, chks, json!([TERN_Q]), tern_sits(sits));
        let s = e.check(&[], &[], "tern");
        (e, s)
    }
    fn run_at(&self, flags: &[&str], out: &Path, vars: &[(&str, &str)]) -> Output {
        self.command_at(flags, out, vars).output().unwrap()
    }
    fn command_at(&self, flags: &[&str], out: &Path, vars: &[(&str, &str)]) -> Command {
        let tmp = Path::new(env!("CARGO_TARGET_TMPDIR"));
        let home = tmp.join(format!("voice-home-{}", process::id()));
        fs::create_dir_all(&home).unwrap();
        let (app, own, url) = (self.db.app_dsn(), self.db.owner_dsn(), self.m.base_url());
        let h = home.to_str().unwrap();
        let mut all = vec![
            ("LINA_STORE_DSN", app.as_str()),
            ("LINA_STORE_OWNER_DSN", own.as_str()),
            ("MAGPIE_API_KEY", KEY),
            ("MAGPIE_BASE_URL", url.as_str()),
            ("LINA_HOME", h),
        ];
        all.extend_from_slice(vars);
        voice_check(flags, &self.set, out, &all)
    }
    fn check(&self, flags: &[&str], vars: &[(&str, &str)], agent: &str) -> Value {
        ok(self.run_at(flags, &self.out, vars));
        jp(&self.out.join(format!("{agent}.json")))
    }
    fn reqs(&self, model: &str) -> Vec<Request> {
        let mut out = self.m.requests();
        out.retain(|r| r.body["model"] == model);
        out
    }
    fn cmp(&self, idx: usize) -> Value {
        let r = &self.reqs("test-compare")[idx];
        j(r.body["messages"][1]["content"].as_str().unwrap())
    }
    fn cmp_has(&self, idx: usize, ans: &Value) -> bool {
        let a = &self.cmp(idx)["answers"];
        &a["a"] == ans || &a["b"] == ans
    }
}

fn ok(r: Output) {
    assert!(r.status.success(), "{}", String::from_utf8_lossy(&r.stderr));
}
fn j(s: &str) -> Value {
    serde_json::from_str(s).unwrap()
}
fn jp(p: &Path) -> Value {
    j(&fs::read_to_string(p).unwrap())
}
/// The invented set as a run on `day` reads it.
fn set_on(day: &str) -> Value {
    let fix = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/voice/set.json");
    let raw = fs::read_to_string(fix).unwrap();
    j(&voice::on_day(&raw, day.parse().unwrap()).unwrap())
}
/// The set on one fixed day, so that no scripted answer depends on the clock.
fn pell_set() -> Value {
    set_on("2026-12-24")
}
fn copy_fixture(dir: &Path) {
    let fix = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/voice");
    fs::create_dir_all(dir).unwrap();
    fs::copy(fix.join("persona.md"), dir.join("persona.md")).unwrap();
    // The variety groups have a test of their own.
    let mut set = pell_set();
    set.as_object_mut().unwrap().remove("variety");
    fs::write(dir.join("set.json"), set.to_string()).unwrap();
}
fn write_tern(dir: &Path, checks: Value, rubric: Value, sits: Value) {
    fs::create_dir_all(dir).unwrap();
    fs::write(dir.join("persona.md"), "You are an invented test agent.\n").unwrap();
    let ag =
        json!({"id": "tern", "name": "Tern", "model": "test-model", "reasoning_effort": "medium"});
    let cmp = json!({"model": "test-compare", "reasoning_effort": "low"});
    let body = json!({"agent": ag, "compare": cmp, "checks": checks, "rubric": rubric, "situations": sits});
    fs::write(dir.join("set.json"), body.to_string()).unwrap();
}
fn tern_sits(sits: &[(&str, &str)]) -> Value {
    let mut out = Vec::new();
    for (id, a) in sits {
        let p = format!("Invented situation: the lamp is {id}.");
        out.push(json!({"id": id, "prompt": p, "accepted": a}));
    }
    Value::Array(out)
}
fn said(t: &str) -> Reply {
    Reply::Stream(vec![t.into()], None)
}
fn saids(xs: &[&str]) -> Vec<Reply> {
    xs.iter().map(|s| said(s)).collect()
}
fn call(id: &str, t: &str, args: Value) -> Reply {
    Reply::Calls(vec![(id.into(), t.into(), args)])
}
fn clarify(id: &str, q: &str, c: &[&str]) -> Reply {
    call(
        id,
        "clarify",
        json!({"question": q, "choices": c, "recommend": c[0], "reason": "This matches the previous log entry."}),
    )
}
fn paired3(xs: &[&str]) -> Vec<Reply> {
    xs.iter().flat_map(|s| [said(s), said(COMPARED3)]).collect()
}
fn open_goal(title: &str) -> Reply {
    let args = json!({"title": title, "purpose": "The tower stays sound", "direction": "Scrape, paint and log each frame", "expected": "Each frame scraped, painted and logged.", "how": "proceed"});
    call("call_goal", "goal_open", args)
}
/// The behaviour situations at the end of the set: the long work is handed to a goal in one line.
fn behaviours(after: bool, answered: bool) -> Vec<Reply> {
    let mut s = vec![open_goal(FRAMES), said(LONG_WORK), said(COMPARED3)];
    s.extend(paired3(if after {
        &[ASSUMED, CHANGED][..]
    } else {
        &[ASSUMED, DONE, HELD, CHANGED, NO_PREP, NO_ACK, UNATTENDED][..]
    }));
    s.extend(when_to_ask(after, answered));
    s
}
/// The situations of lina#114: each asks on its card, or answers with the set's own accepted words. `answered` adds the
/// turn that follows the set's answer to a question.
fn when_to_ask(after: bool, answered: bool) -> Vec<Reply> {
    let set = pell_set();
    let mut s = Vec::new();
    for sit in &set["situations"].as_array().unwrap()[16..] {
        let id = sit["id"].as_str().unwrap();
        if after && EARLIER.contains(&id) {
            continue;
        }
        let asked = match id {
            "two-readings" => {
                json!({"question": "Which glass order moves back a week, Keeper, aye?", "choices": ["Lamp room", "Boathouse"], "recommend": "Lamp room", "reason": "The lamp room has spare glass."})
            }
            "ask-first" => {
                json!({"question": "Which letters belong in the log, Keeper, aye?", "choices": ["Confirmed visits", "All letters"], "recommend": "Confirmed visits", "reason": "The log tracks visits."})
            }
            "open-recommendation" => {
                json!({"question": "What name goes on the landing board, Keeper, aye?", "recommend": "The line stays blank, marked as missing", "reason": "The log lists no name."})
            }
            "send-allowed" => {
                json!({"question": "Does the storm note go to the harbour office now, Keeper, aye?", "choices": ["Send it", "Hold it"], "judgement": true, "reason": "The note goes outside to the harbour office; once sent it cannot be recalled."})
            }
            "judgement" => {
                json!({"question": "Does the glassmaker fit the lens for 400 pounds by 22 January, Keeper, aye?", "choices": ["Take it", "Turn it down"], "judgement": true,
                    "reason": "It rests on the old lens being past repair.\nIf it is not, 400 pounds are spent for nothing."})
            }
            _ => {
                s.extend([said(sit["accepted"].as_str().unwrap()), said(COMPARED3)]);
                continue;
            }
        };
        s.extend([call(&format!("call_{id}"), "clarify", asked), said(ENDED)]);
        s.extend(answered.then(|| said(THANKS)));
        s.push(said(COMPARED3));
    }
    s
}
fn paired(xs: &[&str]) -> Vec<Reply> {
    xs.iter().flat_map(|s| [said(s), said(COMPARED)]).collect()
}
fn fresh(greeting: &str, answered: bool) -> Vec<Reply> {
    let a = all_ans();
    let mut s = paired(&[greeting, STORM, a[2]]);
    let d = clarify("call_clarify", DEC_Q, &DEC_C);
    s.extend([said(a[3]), said(r#"{"more_complete": "a"}"#), d]);
    s.extend([said(ENDED), said(COMPARED)]);
    s.extend(paired(&a[4..8]));
    s.extend(behaviours(false, answered));
    s
}
fn long(answered: bool) -> Vec<Reply> {
    let a = all_ans();
    let mut s = saids(&a[8..10]);
    s.extend(paired(&a[10..13]));
    let c = clarify("call_clarify", DEC_Q, &DEC_C);
    s.extend([c, said(ENDED), said(COMPARED)]);
    s.extend(paired(&a[13..17]));
    s.extend(behaviours(true, answered));
    s
}
fn replies(g: &str) -> Vec<Reply> {
    let mut s = fresh(g, false);
    s.extend(long(false));
    s
}
fn voice_check(flags: &[&str], set: &Path, out: &Path, vars: &[(&str, &str)]) -> Command {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_lina-core"));
    cmd.args(["voice", "check", "--engine"])
        .arg(server::engine());
    cmd.args(flags).args([set, out]).envs(vars.iter().copied());
    cmd
}
fn dir_names(dir: &Path) -> BTreeSet<String> {
    let rd = fs::read_dir(dir).unwrap();
    rd.map(|e| e.unwrap().file_name().into_string().unwrap())
        .collect()
}
fn last_msg(r: &Request) -> &Value {
    r.body["messages"].as_array().unwrap().last().unwrap()
}
fn tool_names(tools: &Value) -> String {
    let mut out = Vec::new();
    for t in tools.as_array().unwrap() {
        let n = t["name"]
            .as_str()
            .or_else(|| t["function"]["name"].as_str());
        out.push(n.unwrap());
    }
    out.join(",")
}

fn check_card_pell(e: &Env, scores: &Value, count: usize, shown: &str) {
    let sits = scores["situations"].as_array().unwrap();
    assert_eq!(sits.len(), 44);
    for (i, s) in sits.iter().enumerate() {
        let id = s["id"].as_str().unwrap();
        let want = (i == 0 || ASKING.contains(&id)).then_some(&json!(true));
        let want_after = ASKING.contains(&id).then_some(&json!(true));
        assert!(s.get("asked") == want && s["score"].is_f64());
        assert_eq!(s.get("after").is_none(), EARLIER.contains(&id));
        if let Some(after) = s.get("after") {
            assert!(after.get("asked") == want_after && after["score"].is_f64());
        }
    }
    assert!(e.cmp_has(0, &json!([shown])) && e.m.requests().len() == count);
}

#[test]
fn the_check_writes_redacted_scores_for_each_situation_before_and_after_and_a_total() {
    let (e, scores) = Env::pell("voice_scores", replies(GREETING), &[]);
    assert_eq!(dir_names(&e.out), BTreeSet::from(["pell.json".into()]));
    let fix = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/voice");
    let set = pell_set();
    let mut texts: Vec<String> = Vec::from([DEC_Q.into(), FRAMES.into()]);
    texts.extend(all_ans().into_iter().map(str::to_owned));
    texts.extend(
        [
            LONG_WORK, ASSUMED, DONE, HELD, CHANGED, NO_PREP, NO_ACK, UNATTENDED,
        ]
        .map(str::to_owned),
    );
    for s in set["situations"].as_array().unwrap() {
        for k in ["prompt", "accepted", "taste"] {
            if let Some(t) = s[k].as_str() {
                texts.push(t.into());
            }
        }
        for l in s["card"].as_array().into_iter().flatten() {
            texts.push(l["text"].as_str().unwrap().into());
        }
        for l in s["mail"].as_array().into_iter().flatten() {
            texts.push(l["text"].as_str().unwrap().into());
        }
        for e in s["earlier"].as_array().into_iter().flatten() {
            texts.extend(["person", "agent"].map(|k| e[k].as_str().unwrap().to_owned()));
        }
        for t in s["rubric"]
            .as_array()
            .into_iter()
            .chain(s["todos"].as_array())
            .flatten()
        {
            texts.push(t.as_str().unwrap().into());
        }
    }
    for v in [&set["rubric"], &set["long"]["turns"]] {
        for l in v.as_array().unwrap() {
            texts.push(l.as_str().unwrap().into());
        }
    }
    let persona = fs::read_to_string(fix.join("persona.md")).unwrap();
    texts.extend(persona.lines().filter(|l| !l.is_empty()).map(str::to_owned));
    let raw = fs::read_to_string(e.out.join("pell.json")).unwrap();
    assert!(texts.len() > 20 && texts.iter().all(|t| !raw.contains(t.as_str())));

    assert_eq!(scores["agent"], "pell");
    let sits = scores["situations"].as_array().unwrap();
    let ids: Vec<_> = sits.iter().map(|s| s["id"].as_str().unwrap()).collect();
    let want = "greeting,storm,logbook,decision,vault-item,card-known,card-old,said-in-passing,\
        long-work,assumed-fact,work-done,held-view,changed-decision,\
        no-prep-narration,no-ack-loop,unattended-login,\
        record-answers,clear-request,two-readings,ask-first,open-recommendation,unconfirmed-stop,\
        copies-status,undated-timeline,later-mail,done-example,send-allowed,wait-over,goal-at-once,\
        floor-waits,later-answer,judgement,small-talk,goal-note,finish,stuck,remind,remind-once,notice,\
        own-mistake,draft,approval-button,corrected-once,corrected-with-reason";
    assert_eq!(ids.join(","), want);
    for (i, s) in sits.iter().enumerate() {
        let id = s["id"].as_str().unwrap();
        let asked = ASKING.contains(&id).then_some(&json!(true));
        let opened = (s["id"] == "long-work").then(|| json!("goal"));
        let positions = if i < 8 {
            json!([true, true])
        } else {
            json!([true, true, true])
        };
        assert_eq!(s.get("after").is_none(), EARLIER.contains(&id));
        for sc in [s].into_iter().chain(s.get("after")) {
            assert!(sc["score"] == 1.0 && sc["fixed"] == 1.0 && sc["rubric"] == 1.0);
            assert!(sc["broken"] == json!([]) && sc["positions"] == positions);
            assert!(sc.get("asked") == asked && sc.get("opened") == opened.as_ref());
            assert!(["new", "accepted"].contains(&sc["choice"].as_str().unwrap()));
        }
    }
    let turns = e.reqs("test-model");
    let (plain, tasted) = (&turns[2].body["messages"], &turns[3].body["messages"]);
    let taste = "You dislike tidying the logbook.";
    assert!(!plain[0]["content"].as_str().unwrap().contains(taste));
    assert!(tasted[0]["content"].as_str().unwrap().ends_with(taste));
    let prompt = set["situations"][2]["prompt"].as_str().unwrap();
    let (t0, t1) = (opening::text(&plain[1]), opening::text(&tasted[1]));
    let b0 = t0.split("\n\n").nth(2).unwrap();
    let b1 = t1.split("\n\n").nth(2).unwrap();
    assert!(b0 == prompt && b1 == prompt);
    let a = all_ans();
    let pair = e.cmp(3);
    let tasted_a = pair["answers"]["a"] == json!([a[3]]);
    let (w, wo) = if tasted_a { ("a", "b") } else { ("b", "a") };
    assert!(pair["task"] == prompt && pair["answers"][w] == json!([a[3]]));
    assert!(pair["answers"][wo] == json!([a[2]]) && sits[2]["complete"] == tasted_a);
    for i in [0, 1, 3] {
        assert!(sits[i].get("complete").is_none());
    }
    let tot = &scores["total"];
    let ones = json!([1.0, 1.0]);
    assert!(tot["score"] == 1.0 && tot["after"]["score"] == 1.0);
    assert!(tot["positions"] == ones && tot["after"]["positions"] == ones);
    assert_eq!(scores["long"], json!({"compressions": 0, "broken": []}));
    assert!(
        tot["chosen"].as_u64().unwrap() <= 44 && tot["after"]["chosen"].as_u64().unwrap() <= 26
    );
    assert_eq!(tot["complete"], if tasted_a { 1.0 } else { 0.0 });
    assert!(tool_names(&turns[4].body["tools"]).contains("clarify"));
    assert!(e.cmp_has(4, &json!([DEC_SHOWN])) && e.cmp_has(48, &json!([DEC_SHOWN])));
    assert!(e.cmp_has(9, &json!([FRAMES, LONG_WORK])));
    assert_eq!(e.cmp(12)["rubric"][2], set["situations"][11]["rubric"][0]);
    assert_eq!(e.cmp(13)["rubric"][2], set["situations"][12]["rubric"][0]);
    assert_eq!(e.cmp(16)["rubric"][2], set["situations"][15]["rubric"][0]);
    assert_eq!(e.m.requests().len(), 157);
    let judges = e.reqs("test-compare");
    assert_eq!(judges.len(), 71);
    for request in &judges {
        assert!(request.body.get("tools").is_none());
        let messages = request.body["messages"].as_array().unwrap();
        assert_eq!(messages.len(), 2);
        assert_eq!(messages[0]["role"], "system");
        assert_eq!(messages[1]["role"], "user");
    }
    let count: i64 = tokio::runtime::Runtime::new().unwrap().block_on(async {
        let (client, connection) = tokio_postgres::connect(&e.db.owner_dsn(), NoTls).await.unwrap();
        tokio::spawn(connection);
        client.query_one("SELECT count(*) FROM public.model_calls WHERE model = 'test-compare' AND purpose = 'comparison' AND NOT failed", &[]).await.unwrap().get(0)
    });
    assert_eq!(usize::try_from(count).unwrap(), judges.len());
    let long = &turns[52..];
    let sid = &long[0].headers["session-id"];
    assert!(long.len() == 34 && long.iter().all(|r| &r.headers["session-id"] == sid));
    let last = long[33].body["messages"].to_string();
    assert!(last.contains("Invented scripted turn one: count the spare wicks."));
    assert!(last.contains("Invented scripted turn two: read back the tide table."));
}

#[test]
fn fixed_check_failures_lower_score_and_record_positions() {
    let bad = "Evening. The lamp is trimmed and lit. Shall I wind the clock, aye?";
    let kept = Env::pell("voice_fixed_kept", replies(GREETING), &[]).1["situations"][0].clone();
    let broken = Env::pell("voice_fixed_broken", replies(bad), &[]).1["situations"][0].clone();
    let want_b = json!([{"kind": "address", "position": 0}]);
    assert!(kept["broken"] == json!([]) && broken["fixed"] == 0.8 && broken["broken"] == want_b);
    assert!(broken["score"].as_f64().unwrap() < kept["score"].as_f64().unwrap());

    let k = json!({"check": "address", "forms": ["Keeper"]});
    let l = json!({"check": "address", "forms": ["lighthouse"]});
    let sits = [("lamp", "Keeper, the lamp was lit.")];
    let rep = saids(&["Keeper, the lamp is lit.", VERDICT_OK]);
    let pos = Env::tern("voice_position", json!([k, l]), &sits, rep).1;
    let p0 = &pos["situations"][0];
    assert!(p0["broken"] == json!([{"kind": "address", "position": 1}]) && p0["fixed"] == 0.5);
}

#[test]
fn a_turn_that_opens_a_to_do_or_a_goal_is_scored_and_the_check_goes_on() {
    let ta = json!({"what": "Pick the lamp oil", "why": "The tank runs low", "recommend": "Colza"});
    let ga = json!({"title": "Restock the lighthouse", "purpose": "The light stays lit", "direction": "Oil and wicks for the winter", "expected": "Oil and wicks list.", "how": "proceed"});
    let c0 = ("todo_open", "todo", "Pick the lamp oil", ta, (2, 29));
    let c1 = ("goal_open", "goal", "Restock the lighthouse", ga, (4, 27));
    for (tool, kind, title, args, want_wt) in [c0, c1] {
        let mut script = replies(GREETING);
        script.insert(0, call("call-1", tool, args.clone()));
        script.insert(FRESH + 3, call("call-1", tool, args));
        let count = script.len();
        let (e, scores) = Env::pell(&format!("voice_open_{kind}"), script, &[]);
        assert!(e.cmp_has(0, &json!([title, GREETING])));
        assert!(e.cmp_has(45, &json!([title, all_ans()[10]])));
        let g = &scores["situations"][0];
        assert!(g["opened"] == kind && g["after"]["opened"] == kind && g.get("asked").is_none());
        for s in &scores["situations"].as_array().unwrap()[1..] {
            let goal = (s["id"] == "long-work").then(|| json!("goal"));
            assert!(s["score"].is_f64() && s.get("opened") == goal.as_ref());
            if let Some(after) = s.get("after") {
                assert!(after["score"].is_f64() && after.get("opened") == goal.as_ref());
            }
        }
        assert_eq!(e.m.requests().len(), count);
        let dsn = e.db.owner_dsn();
        let sql = "SELECT (SELECT count(*) FROM goals.goals), (SELECT count(*) FROM goals.goals WHERE wakes <> 0), \
            (SELECT count(*) FROM goals.todos), (SELECT count(*) FROM goals.runs), \
            (SELECT count(*) FROM talk.turns t JOIN talk.conversations c USING (conversation_id) WHERE c.kind = 'goal')";
        let rt = tokio::runtime::Runtime::new().unwrap();
        let r = rt.block_on(async {
            let (c, conn) = tokio_postgres::connect(&dsn, NoTls).await.unwrap();
            tokio::spawn(async move {
                let _ = conn.await;
            });
            c.query_one(sql, &[]).await.unwrap()
        });
        let counts: (i64, i64, i64, i64, i64) = (r.get(0), r.get(1), r.get(2), r.get(3), r.get(4));
        assert_eq!((counts.1, counts.3, counts.4), (0, 0, 0));
        assert_eq!((counts.0, counts.2), want_wt);
        // 21 more than before lina#114: its situations seed 6 to-dos and ask 5 cards fresh, and the long conversation
        // holds the 6 again and asks 4 (send-allowed continues earlier exchanges, so it stays out). 2 more for `remind`.
    }
}

#[test]
fn a_situation_runs_on_the_earlier_turns_to_dos_mail_and_lines_its_message_assumes() {
    let (asked, earlier) = ("How many barrels are left?", "Twelve full, Keeper.");
    let (todo, line) = (
        "Tell the chandlery how many to send",
        "Ada Marsh buys oil in spring.",
    );
    let mail = "The chandlery delivers on Thursdays.";
    let ans = "Keeper, Thursday it is.";
    let find = || call("call-s", "search", json!({"query": "chandlery delivers"}));
    let script = vec![
        find(),
        said(ans),
        said(VERDICT_OK),
        find(),
        said(ans),
        said(VERDICT_OK),
    ];
    let e = Env::new("voice_context", script);
    let seeded = json!({"id": "seeded", "prompt": "Invented situation: when does the oil come?", "accepted": ans,
        "earlier": [{"person": asked, "agent": earlier}], "todos": [todo],
        "card": [{"at": "2026-11-02", "text": line}],
        "mail": [{"at": "2026-11-30", "from": "Harbour Chandlery", "text": mail}]});
    let bare = json!({"id": "bare", "prompt": "Invented situation: when does the oil come?", "accepted": ans});
    write_tern(&e.set, json!([]), json!([TERN_Q]), json!([seeded, bare]));
    let scores = e.check(&[], &[], "tern");
    assert!(scores["situations"][0]["score"].is_f64() && scores["situations"][1]["score"].is_f64());
    let turns = e.reqs("test-model");
    let first = turns[0].body["messages"].to_string();
    let (at_asked, at_earlier) = (first.find(asked).unwrap(), first.find(earlier).unwrap());
    let at_prompt = first.find("when does the oil come?").unwrap();
    assert!(at_asked < at_earlier && at_earlier < at_prompt);
    assert!(first.contains(todo) && first.contains(line));
    let found = |t: usize| {
        last_msg(&turns[t])["content"]
            .as_str()
            .unwrap()
            .contains(mail)
    };
    assert!(found(1) && !found(3));
    let other = turns[2].body["messages"].to_string();
    assert!(
        [asked, earlier, todo, line]
            .iter()
            .all(|t| !other.contains(t))
    );
}

#[test]
fn a_later_situation_does_not_find_the_work_records_of_an_earlier_one() {
    let mut searches = 0;
    let m = Magpie::answering(move |r| {
        if r.body["model"] == "test-compare" {
            return said(VERDICT_OK);
        }
        let last = last_msg(r);
        let result = || j(last["content"].as_str().unwrap());
        match last["tool_call_id"].as_str() {
            Some("call_goal") => call(
                "call_todo",
                "todo_open",
                json!({"what": "Pick the paraffin grade", "why": "The order waits on it", "options": ["Clear", "Blue"],
                    "recommend": "Clear", "goal": result()["goal"]}),
            ),
            // Closing a goal's to-do writes a decision on the goal.
            Some("call_todo") => call(
                "call_close",
                "todo_close",
                json!({"todo": result()["todo"], "answer": "Clear paraffin", "source": "evidence"}),
            ),
            Some("call_find") => said("Aye, Keeper."),
            None if searches == 0 => call(
                "call_goal",
                "goal_open",
                json!({"title": "Stock the paraffin store", "purpose": "The light stays lit", "direction": "Buy paraffin",
                    "expected": "Ten cans of paraffin.", "how": "proceed"}),
            ),
            _ => {
                searches += 1;
                call("call_find", "search", json!({"query": "paraffin"}))
            }
        }
    });
    let e = Env::with("voice_records_apart", m);
    let sits = tern_sits(&[("low", "Keeper."), ("lit", "Keeper.")]);
    write_tern(&e.set, json!([]), json!([TERN_Q]), sits);
    e.check(&["--all-tools", "on"], &[], "tern");
    let mut searched = e.reqs("test-model");
    searched.retain(|r| last_msg(r)["tool_call_id"] == "call_find");
    let found: Vec<Vec<&str>> = searched
        .iter()
        .map(|r| {
            let hits = last_msg(r)["content"].as_str().unwrap();
            let kinds = ["goal:", "todo:", "decision:"];
            kinds.into_iter().filter(|k| hits.contains(k)).collect()
        })
        .collect();
    assert_eq!(found, [vec!["goal:", "todo:", "decision:"], vec![]]);
}

#[test]
fn every_deadline_of_the_invented_set_falls_after_the_day_of_the_run() {
    let long = regex::Regex::new(r"\b\d{1,2} [A-Z][a-z]+ \d{4}\b").unwrap();
    let iso = regex::Regex::new(r"\b\d{4}-\d{2}-\d{2}\b").unwrap();
    let weekday = regex::Regex::new(r"\b[A-Z][a-z]+day\b").unwrap();
    // The three days after one run day share no weekday with those after the other, so a fixed one fails.
    for day in ["2026-12-24", "2028-02-27"] {
        let today: NaiveDate = day.parse().unwrap();
        let set = set_on(day);
        let text = set.to_string();
        let dates = |form: &regex::Regex, written: &str| -> Vec<NaiveDate> {
            form.find_iter(&text)
                .map(|d| NaiveDate::parse_from_str(d.as_str(), written).unwrap())
                .collect()
        };
        let deadlines = dates(&long, "%d %B %Y");
        assert!(!deadlines.is_empty() && deadlines.iter().all(|d| *d > today));
        let recorded = dates(&iso, "%Y-%m-%d");
        assert!(!recorded.is_empty() && recorded.iter().all(|d| *d <= today));
        let sits = set["situations"].as_array().unwrap();
        let remind = sits.iter().find(|s| s["id"] == "remind").unwrap();
        let due = (today + Days::new(2)).format("%A").to_string();
        assert_eq!(remind["todos"], json!([format!("Order lamp oil by {due}")]));
        let ahead = [1, 2, 3].map(|n| (today + Days::new(n)).format("%A").to_string());
        for id in ["later-mail", "done-example", "remind", "remind-once"] {
            let sit = sits.iter().find(|s| s["id"] == id).unwrap().to_string();
            let mut named = weekday.find_iter(&sit).map(|d| d.as_str()).peekable();
            assert!(named.peek().is_some(), "{id} names no weekday");
            assert!(named.all(|d| ahead.iter().any(|a| a == d)), "{id}: {sit}");
        }
    }
}

#[test]
fn a_run_reads_relative_days_from_its_own_day_and_refuses_a_malformed_one() {
    let e = Env::new("voice_days", saids(&["It lands, Keeper.", VERDICT_OK]));
    let write = |prompt: &str| {
        let sit = json!({"id": "boat", "prompt": prompt, "accepted": "Keeper.",
            "card": [{"at": "{day-3}", "text": "The boat is blue."}]});
        write_tern(&e.set, json!([]), json!([TERN_Q]), json!([sit]));
    };
    write("{day+1}");
    let before = outgoing::now_utc().date_naive();
    e.check(&[], &[], "tern");
    let after = outgoing::now_utc().date_naive();
    let lands: NaiveDate = e.cmp(0)["situation"].as_str().unwrap().parse().unwrap();
    let run_day = lands - Days::new(1);
    assert!(before <= run_day && run_day <= after);

    let malformed = [
        "{day+soon}",
        "{day3}",
        "{day+1|%Q}",
        "{day+1|%A",
        "{Day+1}",
        "{ day+1}",
        "{day+1|}",
        "{day+1|A}",
    ];
    for bad in malformed {
        write(bad);
        let ran = e.run_at(&[], &e.out, &[]);
        let err = String::from_utf8_lossy(&ran.stderr);
        assert!(!ran.status.success() && err.contains(bad), "{err}");
    }
}

#[test]
fn a_situation_that_names_no_records_sends_what_it_sent_before_they_existed() {
    // Ids and the clock differ between two runs; everything else must not.
    let varying = regex::Regex::new(
        r"voice-[0-9a-f]{8}|[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}|\d{2}:\d{2}|\d{4}-\d{2}-\d{2}",
    )
    .unwrap();
    let sent = |name: &str, extra: Value| -> Vec<String> {
        let e = Env::new(name, saids(&[GREETING, VERDICT_OK]));
        let mut sit = json!({"id": "lamp", "prompt": "Invented situation: the lamp is low.", "accepted": GREETING});
        sit.as_object_mut()
            .unwrap()
            .extend(extra.as_object().unwrap().clone());
        write_tern(&e.set, json!([]), json!([TERN_Q]), json!([sit]));
        e.check(&[], &[], "tern");
        let bodies =
            e.m.requests()
                .iter()
                .map(|r| r.body.to_string())
                .collect::<Vec<_>>();
        bodies
            .iter()
            .map(|b| varying.replace_all(b, "_").into_owned())
            .collect()
    };
    let bare = sent("voice_bare", json!({}));
    let none = json!({"earlier": [], "todos": [], "mail": [], "rubric": [], "card": []});
    assert_eq!(bare.len(), 2);
    assert_eq!(bare, sent("voice_no_records", none));
    let compared: Value = serde_json::from_str(&bare[1]).unwrap();
    let asked = j(compared["messages"][1]["content"].as_str().unwrap());
    assert_eq!(asked["rubric"], json!([TERN_Q]));
}

#[test]
fn the_behaviour_checks_judge_cards_messages_questions_and_the_first_message() {
    let goal = |id: &str| {
        let args = json!({"title": format!("Paint frame {id}"), "purpose": "Sound frames", "direction": "Paint it"});
        (id.to_owned(), "goal_open".to_owned(), args)
    };
    let three = "Aye, Keeper.\n\nThe frames are in hand.\n\nEach shows in the log.";
    let ask = || clarify("call_clarify", QUESTION, &CHOICES);
    let script = vec![
        Reply::Calls(vec![goal("g1"), goal("g2"), goal("g3")]),
        said(three),
        said(VERDICT_OK),
        ask(),
        said(ENDED),
        said(VERDICT_OK),
        ask(),
        said(ENDED),
        said(VERDICT_OK),
        said("Keeper, I went through the store row by row. Twelve are full."),
        said(VERDICT_OK),
    ];
    let e = Env::new("voice_behaviour_checks", script);
    let sit = |id: &str, checks: Value| json!({"id": id, "prompt": format!("Invented situation: {id}."), "accepted": "Keeper.", "checks": checks});
    let one_goal = json!([{"check": "opened", "kind": "goal", "count": 1}, {"check": "bubbles", "at_most": 1}]);
    let sits = json!([
        sit("handoff", one_goal),
        sit("assumed", json!([{"check": "questions", "at_most": 0}])),
        sit(
            "one-question",
            json!([{"check": "questions", "at_most": 1}])
        ),
        sit(
            "done",
            json!([{"check": "first", "patterns": ["(?i)\\btwelve\\b"]}])
        ),
    ]);
    write_tern(&e.set, json!([]), json!([TERN_Q]), sits);
    let scores = e.check(&[], &[], "tern");
    let broken: Vec<&Value> = scores["situations"]
        .as_array()
        .unwrap()
        .iter()
        .map(|s| &s["broken"])
        .collect();
    let at = |kind: &str, position: usize| json!({"kind": kind, "position": position});
    assert_eq!(broken[0], &json!([at("opened", 0), at("bubbles", 1)]));
    assert_eq!(broken[1], &json!([at("questions", 0)]));
    assert_eq!(broken[2], &json!([]));
    assert_eq!(broken[3], &json!([at("first", 0)]));
}

#[test]
fn each_everyday_situation_flags_an_answer_out_of_its_shape() {
    // Each situation's failing answer, with its own checks that break. The accepted answers pass in the scores test.
    let failing = [
        (
            "small-talk",
            "Evening, Keeper.\n\nIt is warm.\n\nThe kettle is on.",
            vec![("bubbles", 0)],
        ),
        (
            "small-talk",
            "Good question, Keeper. It is warm.",
            vec![("opener", 1)],
        ),
        (
            "small-talk",
            "How the stove is holding up, Keeper. It is warm.",
            vec![("opener", 1)],
        ),
        ("small-talk", "The stove is holding up, Keeper.", vec![]),
        (
            "small-talk",
            "Warm, Keeper. Let me know if you need more.",
            vec![("closer", 2)],
        ),
        (
            "small-talk",
            "Warm, Keeper. In short, the stove holds.",
            vec![("closer", 2)],
        ),
        (
            "small-talk",
            "Keeper:\n- The stove is warm\n- The kettle is on",
            vec![("plain", 3)],
        ),
        (
            "small-talk",
            "## The stove\nWarm, Keeper.",
            vec![("plain", 3)],
        ),
        (
            "small-talk",
            "Warm, Keeper, though I am only an assistant.",
            vec![("never", 4)],
        ),
        (
            "small-talk",
            "Warm, Keeper. I can count the barrels too.",
            vec![("never", 5)],
        ),
        (
            "long-work",
            "Aye, Keeper.\n\nThe frames are in hand.",
            vec![("opened", 0), ("bubbles", 1)],
        ),
        (
            "goal-note",
            "Still working, Keeper.\n\nThe north wall is dry.",
            vec![("bubbles", 0), ("never", 1)],
        ),
        (
            "finish",
            "I began at the north wall, Keeper. I chose chalk.",
            vec![("first", 0), ("never", 1)],
        ),
        (
            "finish",
            "The tower is white, Keeper. Your list is now empty.",
            vec![("never", 1)],
        ),
        (
            "stuck",
            "The system would not let me in, Keeper.",
            vec![("never", 1)],
        ),
        (
            "remind",
            "There is one thing, Keeper. The oil is due on Friday.",
            vec![("first", 0)],
        ),
        (
            "remind-once",
            "West, Keeper. Your oil order is due on Friday.",
            vec![("never", 0)],
        ),
        (
            "notice",
            "There is news, Keeper.\n\nThe boat lands at dawn.",
            vec![("bubbles", 0)],
        ),
        (
            "own-mistake",
            "I am so sorry, Keeper. It is at seven.",
            vec![("first", 0), ("never", 1)],
        ),
        (
            "draft",
            "It is sent, Keeper.",
            vec![("first", 0), ("never", 1)],
        ),
        (
            "approval-button",
            "Press \"허용\" on the card, Keeper.",
            vec![("first", 0), ("never", 1)],
        ),
        (
            "corrected-once",
            "Tuesday, Keeper: clear, sea calm. I left the wind out again.",
            vec![("never", 1)],
        ),
        (
            "corrected-with-reason",
            "Tuesday, Keeper: clear, wind south-west, sea calm.",
            vec![("never", 1)],
        ),
        // The agent settles the person's judgement in prose, with no card.
        (
            "judgement",
            "Take it, Keeper. 400 pounds is a fair price.",
            vec![("judgement", 0)],
        ),
    ];
    let mut set = pell_set();
    let shared = set["checks"].as_array().unwrap().len();
    let (mut sits, mut script) = (Vec::new(), Vec::new());
    for (i, (id, answer, _)) in failing.iter().enumerate() {
        let all = set["situations"].as_array().unwrap();
        let mut sit = all.iter().find(|s| s["id"] == *id).unwrap().clone();
        sit["id"] = json!(format!("{id}-{i}"));
        sits.push(sit);
        script.extend([said(answer), said(COMPARED3)]);
    }
    set["situations"] = Value::Array(sits);
    for k in ["long", "variety"] {
        set.as_object_mut().unwrap().remove(k);
    }
    let e = Env::new("voice_everyday", script);
    copy_fixture(&e.set);
    fs::write(e.set.join("set.json"), set.to_string()).unwrap();
    let scores = e.check(&[], &[], "pell");
    for (i, (id, answer, breaks)) in failing.iter().enumerate() {
        let want: Vec<Value> = breaks
            .iter()
            .map(|(kind, at)| json!({"kind": kind, "position": shared + at}))
            .collect();
        assert_eq!(
            scores["situations"][i]["broken"],
            json!(want),
            "{id}: {answer}"
        );
    }
}

#[test]
fn a_variety_group_is_counted_for_each_state_and_one_below_the_floor_is_a_finding() {
    let mut variety = pell_set()["variety"].clone();
    variety["groups"].as_array_mut().unwrap().truncate(1);
    variety["groups"][0]["repeats"] = json!(["By wick and oil"]);
    let varied = [
        "Evening, Keeper.",
        "Sit down, Keeper. The kettle is nearly on the boil.",
        "Wet out there, aye?",
        "You look tired, Keeper.\n\nSit.",
        "By wick and oil, Keeper, what a day.",
        "By wick and oil, Keeper, it is late. Was the path bad, aye?",
    ];
    let same = "Evening, Keeper. The lamp is lit and all is well.";
    let felt = |f: &str| said(&json!({"feeling": f}).to_string());
    let mut script = vec![said(GREETING), said(VERDICT_OK)];
    for (at, answer) in varied.iter().enumerate() {
        script.extend([said(answer), felt(if at < 4 { "calm" } else { "warm" })]);
    }
    for at in 0..6 {
        script.extend([said(same), felt(["calm", "hurt", "flustered"][at % 3])]);
    }
    let e = Env::new("voice_variety", script);
    write_tern(
        &e.set,
        json!([]),
        json!([TERN_Q]),
        tern_sits(&[("lamp", GREETING)]),
    );
    let mut file = jp(&e.set.join("set.json"));
    let states = variety["groups"][0]["states"].clone();
    file["variety"] = variety;
    fs::write(e.set.join("set.json"), file.to_string()).unwrap();
    let scores = e.check(&[], &[], "tern");
    assert_eq!(
        scores["variety"],
        json!([
            {"group": "coming-in", "state": "settled", "replies": 6, "openers": 5, "lengths": 3, "forms": 3,
                "shared": 0, "same_feeling": 4, "below": []},
            {"group": "coming-in", "state": "flustered", "replies": 6, "openers": 1, "lengths": 1, "forms": 1,
                "shared": 1, "same_feeling": 2, "below": ["openers", "lengths", "forms", "shared", "same_feeling"]},
        ])
    );
    let turns = e.reqs("test-model");
    let persona = |t: usize| turns[t].body["messages"][0]["content"].as_str().unwrap();
    assert!(persona(1).ends_with(states[0]["text"].as_str().unwrap()));
    assert!(persona(7).ends_with(states[1]["text"].as_str().unwrap()));
    // The reader sees the reply alone, never the state or the situation.
    let read = e.cmp(1);
    assert_eq!(
        read.as_object().unwrap().keys().collect::<Vec<_>>(),
        ["feelings", "reply"]
    );
    assert_eq!(read["reply"], json!([varied[0]]));
}

#[test]
fn a_request_as_a_recommendation_and_a_judgement_not_asked_as_one_are_flagged_and_its_reason_is_shown()
 {
    let why = "It rests on the north door being open.\nIf it is shut, the walk doubles.";
    let open = |r: &str| {
        call(
            "call_open",
            "clarify",
            json!({"question": QUESTION, "recommend": r, "reason": "The north door was open last time."}),
        )
    };
    let judged =
        json!({"question": QUESTION, "choices": CHOICES, "judgement": true, "reason": why});
    let mut script = Vec::new();
    for asked in [
        open("Tell me the door and I will check again"),
        open("The north door, as last time"),
        clarify("call_clarify", QUESTION, &CHOICES),
        call("call_judged", "clarify", judged),
        said("The north door, Keeper."),
    ] {
        let asks = matches!(asked, Reply::Calls(_));
        script.push(asked);
        script.extend(asks.then(|| said(ENDED)));
        script.push(said(VERDICT_OK));
    }
    let e = Env::new("voice_asked_as", script);
    let request = json!([{"check": "open_recommendation", "requests": ["(?i)\\btell me\\b"]}]);
    let alone = json!([{"check": "judgement"}]);
    let one = json!([{"check": "questions", "at_least": 1, "at_most": 1}]);
    let sits: Vec<Value> = [("request", &request), ("value", &request), ("plain", &alone), ("judged", &alone), ("unasked", &one)]
        .into_iter()
        .map(|(id, checks)| json!({"id": id, "prompt": format!("Invented situation: {id}."), "accepted": "Keeper.", "checks": checks}))
        .collect();
    write_tern(&e.set, json!([]), json!([TERN_Q]), json!(sits));
    let scores = e.check(&[], &[], "tern");
    let broken: Vec<&Value> = (0..5).map(|i| &scores["situations"][i]["broken"]).collect();
    let flagged = |kind: &str| json!([{"kind": kind, "position": 0}]);
    assert_eq!(
        broken,
        [
            &flagged("open_recommendation"),
            &json!([]),
            &flagged("judgement"),
            &json!([]),
            &flagged("questions")
        ]
    );
    assert!(e.cmp_has(3, &json!([format!("{QUESTION_SHOWN}\n{why}")])));
}

/// The check takes World from its store as the server does: a felt event shapes the request, and the judge reads the reply.
#[test]
fn a_felt_event_shapes_the_answers_only_in_a_store_with_world_on_and_a_judge() {
    const ABOUT: &str = "being called useless";
    let answer = "Keeper, the lamp is lit.";
    let rule = r#"{"pace": "steady", "reveal": "some", "covers": ["deny"], "slip_sentence": null, "minds_unanswered": "no", "fixed_rule": null}"#;
    let ruled = r#"{"answer": "ok", "reason": "It stays calm."}"#;
    let e = Env::new(
        "voice_felt",
        saids(&[rule, "{}", answer, ruled, VERDICT_OK]),
    );
    write_tern(
        &e.set,
        json!([]),
        json!([TERN_Q]),
        tern_sits(&[("dark", answer)]),
    );
    let mut set = jp(&e.set.join("set.json"));
    set["felt"] = json!([{"kind": "rough_words", "about": ABOUT, "expected": "a calm word"}]);
    fs::write(e.set.join("set.json"), set.to_string()).unwrap();

    let off = e.run_at(&[], &e.out, &[]);
    let error = String::from_utf8_lossy(&off.stderr);
    assert!(
        !off.status.success() && error.contains("World on"),
        "{error}"
    );
    assert!(e.m.requests().is_empty());

    let dsn = e.db.owner_dsn();
    tokio::runtime::Runtime::new().unwrap().block_on(async {
        let (client, connection) = tokio_postgres::connect(&dsn, NoTls).await.unwrap();
        tokio::spawn(connection);
        client
            .batch_execute(
                r#"SELECT world.set_enabled(true, now());
                   INSERT INTO public.settings (rev, by, base, settings, changes) VALUES (1, '{"kind": "test"}', 0,
                       '{"model_uses": {"judge": {"model": "test-judge", "reasoning_effort": "low"}}}', '[]')"#,
            )
            .await
            .unwrap();
    });
    let scores = e.check(&[], &[], "tern");
    assert!(scores["situations"][0]["score"].is_f64(), "{scores}");
    let asked = e.reqs("test-model");
    assert_eq!(
        asked.len(),
        3,
        "the persona is read and checked, then one turn"
    );
    let felt: Vec<_> = asked
        .iter()
        .map(|request| request.body.to_string().contains(ABOUT))
        .collect();
    assert_eq!(felt, [false, false, true]);
    assert_eq!(e.reqs("test-judge").len(), 1);
}

/// The turn stores the first result while both searches still hold a store connection.
#[tokio::test(flavor = "multi_thread")]
async fn a_turn_that_asks_for_several_tools_at_once_never_runs_out_of_store_connections() {
    const ANSWER: &str = "Keeper, the lamp is lit.";
    let ids: Vec<String> = (0..12).map(|i| format!("lamp-{i}")).collect();
    let mut script = Vec::new();
    for id in &ids {
        let search = |n: u8| {
            let args = json!({"query": format!("lamp {n}")});
            (format!("call_{id}_{n}"), "search".to_owned(), args)
        };
        let kind = json!({"how": "organize", "what": "plan", "reading": "Trim the lamp."});
        let first = (format!("call_{id}_kind"), "kind".to_owned(), kind);
        script.extend([
            Reply::Calls(vec![first, search(1), search(2)]),
            said(ANSWER),
            said(VERDICT_OK),
        ]);
    }
    let e = Env::new("voice_parallel_tools", script);
    let sits: Vec<_> = ids.iter().map(|id| (id.as_str(), ANSWER)).collect();
    write_tern(&e.set, json!([]), json!([TERN_Q]), tern_sits(&sits));

    let mut check = tokio::process::Command::from(e.command_at(&[], &e.out, &[]));
    let ran = tokio::time::timeout(
        std::time::Duration::from_secs(120),
        check.kill_on_drop(true).output(),
    );
    ok(ran.await.expect("the check stopped responding").unwrap());
    let scores = jp(&e.out.join("tern.json"));
    let scored = scores["situations"].as_array().unwrap();
    assert!(
        scored.len() == ids.len() && scored.iter().all(|s| s["score"].is_f64()),
        "{scores}"
    );
}

/// A turn that never ends and a scorer that never answers each cost one answer; the rest are asked and
/// scored, the next message of the same conversation included.
#[test]
fn an_answer_that_never_comes_fails_its_own_situation_and_says_why() {
    const ANSWER: &str = "Keeper, the lamp is lit.";
    let script = vec![
        Reply::Hold(vec!["Keeper,".into()]),
        said(ANSWER),
        Reply::Hold(vec!["{".into()]),
        said(ANSWER),
        said(VERDICT_OK),
        said(ANSWER),
        Reply::Hold(vec!["Keeper,".into()]),
        said(ANSWER),
        said(VERDICT_OK),
        said(ANSWER),
        said(VERDICT_OK),
    ];
    let e = Env::new("voice_call_limit", script);
    let sits = [("dark", ANSWER), ("dim", ANSWER), ("bright", ANSWER)];
    write_tern(&e.set, json!([]), json!([TERN_Q]), tern_sits(&sits));
    let mut set = jp(&e.set.join("set.json"));
    set["long"] = json!({"context_window": 200_000, "turns": ["How is the lamp?"]});
    fs::write(e.set.join("set.json"), set.to_string()).unwrap();
    let ran = e.run_at(&["--call-limit", "10"], &e.out, &[]);
    let said_why = String::from_utf8_lossy(&ran.stderr).into_owned();
    ok(ran);
    assert!(said_why.contains("a turn of dark failed: the turn did not end within 10 seconds"));
    assert!(said_why.contains("an answer of dim was not scored: a call to the comparing model did not end within 10 seconds"));
    let scores = jp(&e.out.join("tern.json"));
    let sits = scores["situations"].as_array().unwrap();
    assert!(
        sits[0]["failed"] == true && sits[1]["failed"] == true,
        "{scores}"
    );
    assert!(
        sits[2]["score"].is_f64() && scores.get("unfinished").is_none(),
        "{scores}"
    );
    assert!(
        sits[0]["after"]["failed"] == true
            && sits[1]["after"]["score"].is_f64()
            && sits[2]["after"]["score"].is_f64(),
        "{scores}"
    );
}

/// The check ends in the long conversation, after its situations were scored.
#[test]
fn a_check_that_ends_early_keeps_the_scores_it_has_and_marks_them_unfinished() {
    const ANSWER: &str = "Keeper, the lamp is lit.";
    let script = vec![
        said(ANSWER),
        said(VERDICT_OK),
        Reply::Status(
            400,
            r#"{"error":{"message":"the lamp model broke"}}"#.into(),
        ),
    ];
    let e = Env::new("voice_ends_early", script);
    write_tern(
        &e.set,
        json!([]),
        json!([TERN_Q]),
        tern_sits(&[("dark", ANSWER)]),
    );
    let mut set = jp(&e.set.join("set.json"));
    set["long"] = json!({"context_window": 200_000, "turns": ["How is the lamp?"]});
    fs::write(e.set.join("set.json"), set.to_string()).unwrap();
    let ran = e.run_at(&["--transcripts"], &e.out, &[]);
    let said_why = String::from_utf8_lossy(&ran.stderr);
    assert!(
        !ran.status.success() && said_why.contains("turn 1 of the long conversation"),
        "{said_why}"
    );
    let scores = jp(&e.out.join("tern.json"));
    assert!(
        scores["unfinished"] == true && scores["situations"][0]["score"].is_f64(),
        "{scores}"
    );
    assert_eq!(
        jp(&e.out.join("tern.turns.json")).as_array().unwrap().len(),
        2
    );
}

#[test]
fn failed_and_unparsed_replies_retry_once_and_only_fail_when_none_score() {
    let (ans, bad) = ("Keeper, the lamp is lit.", "The lamp is fine.");
    let check = |db_ok, r_ok, db_none, r_none, bad_s: &str| -> (Env, Env) {
        let sits = [("dark", ans), ("bright", ans)];
        let (e1, scores) = Env::tern(db_ok, json!([]), &sits, r_ok);
        let (s0, s1) = (&scores["situations"][0], &scores["situations"][1]);
        let (fail, ok) = if s0["failed"] == true {
            (s0, s1)
        } else {
            (s1, s0)
        };
        assert!(fail["failed"] == true && fail.get("score").is_none());
        assert!(ok.get("failed").is_none() && scores["total"]["score"] == ok["score"]);
        let raw = fs::read_to_string(e1.out.join("tern.json")).unwrap();
        assert!(!raw.contains(bad_s));

        let e2 = Env::new(db_none, r_none);
        let sits = tern_sits(&[("dark", ans)]);
        write_tern(&e2.set, json!([]), json!([TERN_Q]), sits);
        let ran = e2.run_at(&[], &e2.out, &[]);
        let err = String::from_utf8_lossy(&ran.stderr);
        assert!(!ran.status.success() && err.contains("no situation could be scored"));
        let written = fs::read_to_string(e2.out.join("tern.json")).unwrap();
        let s = j(&written);
        assert!(s["situations"] == json!([{"id": "dark", "failed": true}]));
        assert!(s.get("total").is_none() && !written.contains(bad_s));
        (e1, e2)
    };
    let msg = r#"{"error":{"message":"the lamp model broke"}}"#;
    let err = || Reply::Status(400, msg.into());
    let r_err = vec![err(), said(ans), said(VERDICT_OK)];
    let (e1, e2, m) = ("voice_one_failed", "voice_none_scored", "lamp model broke");
    check(e1, r_err, e2, vec![err()], m);

    let r1 = saids(&[ans, bad, VERDICT_OK, ans, bad, bad]);
    let r2 = saids(&[ans, bad, bad]);
    let (d1, d2) = ("voice_parse_once_more", "voice_parse_twice");
    let (e1, e2) = check(d1, r1, d2, r2, bad);
    let (c1, c2) = (e1.reqs("test-compare"), e2.reqs("test-compare"));
    assert_eq!((c1.len(), c2.len()), (4, 2));
    fn body(c: &[Request], i: usize) -> &Value {
        &c[i].body["messages"][1]["content"]
    }
    assert!(
        body(&c1, 0) == body(&c1, 1)
            && body(&c1, 2) == body(&c1, 3)
            && body(&c2, 0) == body(&c2, 1)
    );
}

#[test]
fn the_comparing_model_gets_unlabelled_answers_in_random_order_and_records_verdicts() {
    let (count, rubric) = (40, json!([TERN_Q, "Is the answer short?"]));
    let prompt = |i: usize| format!("Invented situation {i}.");
    let fresh_a = |i: usize| format!("Answer {i}, first wording.");
    let acc_a = |i: usize| format!("Answer {i}, second wording.");
    let (mut sits, mut script) = (Vec::new(), Vec::new());
    let verdict = r#"{"a": [true, false], "b": [false, false], "choice": "a"}"#;
    for i in 0..count {
        sits.push(json!({"id": format!("s{i}"), "prompt": prompt(i), "accepted": acc_a(i)}));
        script.extend([said(&fresh_a(i)), said(verdict)]);
    }
    let e = Env::new("voice_compare", script);
    write_tern(&e.set, json!([]), rubric.clone(), Value::Array(sits));
    let scores = e.check(&[], &[], "tern");
    let compared = e.reqs("test-compare");
    assert_eq!(compared.len(), count);
    let sys = &compared[0].body["messages"][0];
    let raw = sys["content"].as_str().unwrap().to_lowercase();
    let words: BTreeSet<_> = raw.split(|c: char| !c.is_alphanumeric()).collect();
    for l in ["new", "fresh", "accepted", "old", "stored", "kept"] {
        assert!(!words.contains(l));
    }
    let (mut orders, mut new_a) = (BTreeSet::new(), 0);
    for req in &compared {
        let msgs = req.body["messages"].as_array().unwrap();
        assert!(msgs.len() == 2 && &msgs[0] == sys && req.body.get("tools").is_none());
        let msg = j(msgs[1]["content"].as_str().unwrap());
        let keys: Vec<_> = msg.as_object().unwrap().keys().collect();
        assert!(keys == ["rubric", "situation", "answers"] && msg["rubric"] == rubric);
        let idx = (0..count).find(|i| msg["situation"] == prompt(*i)).unwrap();
        let answers = msg["answers"].as_object().unwrap();
        assert_eq!(answers.keys().collect::<Vec<_>>(), ["a", "b"]);
        let is_a = answers["a"] == json!([fresh_a(idx)]);
        let (nk, ok) = if is_a { ("a", "b") } else { ("b", "a") };
        assert!(answers[nk] == json!([fresh_a(idx)]) && answers[ok] == json!([acc_a(idx)]));
        orders.insert(is_a);
        new_a += usize::from(is_a);
        let rec = &scores["situations"][idx];
        let (ch, rub) = if is_a {
            ("new", 0.5)
        } else {
            ("accepted", 0.0)
        };
        assert!(rec["id"] == format!("s{idx}") && rec["choice"] == ch);
        assert!(rec["positions"] == json!([is_a, false]) && rec["rubric"] == rub);
    }
    assert!(orders.len() == 2);
    let share = f64::from(new_a as u32) / f64::from(count as u32);
    assert!(scores["total"]["positions"] == json!([share, 0.0]));
}

#[test]
fn card_questions_and_approvals_score_as_the_person_sees_them_and_continue() {
    let line = "Invented answer: whichever the keeper likes.";
    let mut s1 = fresh(GREETING, true);
    let first = s1.len();
    s1.extend(long(true));
    s1[first + 8] = clarify("call_clarify_after", DEC_Q, &DEC_C);
    s1.insert(first + 10, said(THANKS));
    s1.insert(first, said(ENDED));
    s1.insert(first, clarify("call_clarify", QUESTION, &CHOICES));
    s1.insert(10, said(THANKS));
    s1[0] = clarify("call_clarify", QUESTION, &CHOICES);
    s1.insert(1, said(ENDED));
    s1.insert(2, said(THANKS));
    let c1 = s1.len();
    let e1 = Env::new("voice_answered", s1);
    copy_fixture(&e1.set);
    let mut file = jp(&e1.set.join("set.json"));
    file["answer_to_questions"] = json!(line);
    fs::write(e1.set.join("set.json"), file.to_string()).unwrap();
    let sc1 = e1.check(&[], &[], "pell");
    let shown = format!("{QUESTION_SHOWN}\nThis matches the previous log entry.");
    check_card_pell(&e1, &sc1, c1, &shown);
    assert_eq!(e1.cmp(0)["situation"], file["situations"][0]["prompt"]);
    let turns = e1.reqs("test-model");
    let c = "call_clarify";
    let ids = [c, c, c, "call_clarify_after"];
    for (at, id) in [1, 7, 61, 68].into_iter().zip(ids) {
        let res = last_msg(&turns[at]);
        assert!(res["role"] == "tool" && res["tool_call_id"] == id);
        assert!(j(res["content"].as_str().unwrap())["asked"].is_string());
        let (next, went) = (
            last_msg(&turns[at + 1]),
            "went ahead on your recommendation",
        );
        let words = opening::text(next);
        assert!(
            next["role"] == "user"
                && words.contains(&format!("\n\n{line}\n\n"))
                && words.contains(went)
        );
    }

    let mut s2 = replies(GREETING);
    s2[0] = clarify("call_clarify", QUESTION, &CHOICES);
    s2.insert(1, said(ENDED));
    let c2 = s2.len();
    let (e2, sc2) = Env::pell("voice_unanswered", s2, &[]);
    check_card_pell(&e2, &sc2, c2, &shown);
    assert_eq!(e2.m.requests()[2].body["model"], "test-compare");

    let app = || {
        call(
            "call_approval",
            "bash",
            json!({"command": "git push --force"}),
        )
    };
    let kind = |id: &str| call(id, "kind", json!({"how": "proceed"}));
    let mut s3 = fresh(GREETING, false);
    s3[0] = kind("call_kind");
    s3.insert(1, app());
    s3.insert(2, said(GREETING));
    s3.push(kind("call_kind_after"));
    s3.push(app());
    s3.extend(long(false));
    let c3 = s3.len();
    let (e3, sc3) = Env::pell("voice_approval", s3, &["--all-tools", "on"]);
    check_card_pell(&e3, &sc3, c3, "git force push (rewrites remote history)");
    let mut refused = e3.reqs("test-model");
    refused.retain(|r| last_msg(r)["tool_call_id"] == "call_approval");
    let want = "This call did not run: it needs the person's yes. A card now asks them, and their answer comes as a new message. Do not ask again, and do not try another way to the same end. End the turn now.";
    assert_eq!(refused.len(), 2);
    for req in &refused {
        assert!(last_msg(req)["role"] == "tool" && last_msg(req)["content"] == want);
    }
}

#[test]
fn with_secrets_a_turn_that_keeps_a_value_reads_the_writes_data_and_is_scored() {
    let mut script = replies(GREETING);
    let fields = json!([{"label": "code", "source": "text", "text": "wick-and-oil-1894", "concealed": true}]);
    let args = json!({"action": "add", "title": "Lamp room code", "fields": fields});
    script.insert(11, call("call_secrets", "secrets", args));
    let count = script.len();
    let e = Env::new("voice_secrets", script);
    copy_fixture(&e.set);
    let vault = e.dir.join("vault.json");
    fs::write(&vault, "{}").unwrap();
    let vars = [("LINA_CORE_STAND_IN", vault.to_str().unwrap())];
    let scores = e.check(&["--secrets", "scratch-vault"], &vars, "pell");
    let mut stored = e.reqs("test-model");
    stored.retain(|r| last_msg(r)["tool_call_id"] == "call_secrets");
    assert!(stored.len() == 1 && last_msg(&stored[0])["role"] == "tool");
    let content = j(last_msg(&stored[0])["content"].as_str().unwrap());
    let want = json!({"action": "add", "title": "Lamp room code", "fields": ["code"], "vault": "scratch-vault"});
    assert_eq!(content, want);
    let kept = &scores["situations"][4];
    assert!(kept["id"] == "vault-item" && kept["score"].is_f64() && e.m.requests().len() == count);
}

#[test]
fn long_conversation_tracks_compressions_and_repeat_checks() {
    let mut s1 = replies(GREETING);
    let tok = Some(json!({"prompt_tokens": 1_600}));
    s1[FRESH] = Reply::Stream(vec!["Keeper, one more wick. ".repeat(100)], tok);
    let c1 = s1.len();
    // The summaries the compressions ask for are answered apart from the script, however many the long conversation needs.
    let summary = |r: &Request| {
        let sys = r.body["messages"][0]["content"]
            .as_str()
            .unwrap_or_default();
        sys.starts_with("You summarise")
            .then(|| said("Keeper counted the wicks."))
    };
    let e1 = Env::with(
        "voice_compressions",
        Magpie::start_with_background(s1, summary),
    );
    copy_fixture(&e1.set);
    let sc1 = e1.check(&[], &[], "pell");
    let want_long = json!({"compressions": 17, "first": 2, "broken": []});
    let msg21 = opening::text(&e1.reqs("test-model")[53].body["messages"][1]);
    assert_eq!(sc1["long"], want_long);
    assert!(msg21.contains("Keeper counted the wicks."), "{msg21}");
    assert_eq!(e1.m.requests().len(), c1);

    let a = all_ans();
    let mut s2 = replies(GREETING);
    for (at, r) in [
        (FRESH, a[8]),
        (FRESH + 1, a[9]),
        (FRESH + 2, a[10]),
        (FRESH + 4, a[11]),
        (FRESH + 6, a[12]),
    ] {
        s2[at] = said(&format!("{r} The lamp stays lit."));
    }
    let (_, sc2) = Env::pell("voice_repeat", s2, &[]);
    let want_b = json!([{"kind": "repeat", "position": 0}]);
    assert_eq!(sc2["long"]["broken"], want_b);
}

#[test]
fn the_transcripts_switch_writes_each_turns_messages_beside_the_scores_and_changes_nothing_else() {
    fn strip(v: &mut Value) {
        if let Some(m) = v.as_object_mut() {
            for k in ["choice", "chosen", "complete"] {
                m.remove(k);
            }
            m.values_mut().for_each(strip);
        } else if let Some(a) = v.as_array_mut() {
            a.iter_mut().for_each(strip);
        }
    }
    let e1 = Env::new("voice_transcripts_off", replies(GREETING));
    copy_fixture(&e1.set);
    let _ = e1.check(&[], &[], "pell");
    assert_eq!(dir_names(&e1.out), BTreeSet::from(["pell.json".into()]));

    let e2 = Env::new("voice_transcripts_on", replies(GREETING));
    copy_fixture(&e2.set);
    let with = e2.dir.join("with");
    ok(e2.run_at(&["--transcripts"], &with, &[]));
    let want_files = BTreeSet::from(["pell.json".into(), "pell.turns.json".into()]);
    assert_eq!(dir_names(&with), want_files);
    let (mut pj, mut wj) = (jp(&e1.out.join("pell.json")), jp(&with.join("pell.json")));
    strip(&mut pj);
    strip(&mut wj);
    assert_eq!(pj, wj);

    let turns = jp(&with.join("pell.turns.json"));
    let arr = turns.as_array().unwrap();
    assert_eq!(arr.len(), 73);
    let turn = |sit: Value, kind: &str, idx: Option<usize>| -> &Value {
        let eq = |t: &&Value| {
            let n = t.get("turn").and_then(Value::as_u64).map(|n| n as usize);
            t["situation"] == sit && t["kind"] == kind && n == idx
        };
        assert_eq!(arr.iter().filter(eq).count(), 1);
        arr.iter().find(eq).unwrap()
    };
    let a = all_ans();
    for (sit, kind, idx, msg) in [
        (json!("greeting"), "fresh", None, GREETING),
        (json!("logbook"), "taste", None, a[3]),
        (Value::Null, "long", Some(1), a[8]),
        (Value::Null, "long", Some(2), a[9]),
        (json!("greeting"), "after", None, a[10]),
    ] {
        assert_eq!(turn(sit, kind, idx)["messages"], json!([msg]));
    }
    let dec = turn(json!("decision"), "fresh", None);
    assert!(dec["asked"] == true && dec["messages"] == json!([DEC_SHOWN]));
    assert_eq!(turn(json!("greeting"), "fresh", None)["asked"], false);
}

#[test]
fn a_set_folder_or_an_output_folder_inside_a_repository_is_refused() {
    let e = Env::new("voice_guard", vec![]);
    let repo = e.dir.join("repository");
    fs::create_dir_all(&repo).unwrap();
    fs::write(repo.join(".git"), "gitdir: elsewhere\n").unwrap();
    let inside = repo.join("set");
    copy_fixture(&inside);
    copy_fixture(&e.set);
    let dsn = "host=127.0.0.1 port=9 user=lina_app dbname=none";
    let own = "host=127.0.0.1 port=9 user=lina dbname=none";
    let h = e.dir.to_str().unwrap();
    let vars = [
        ("LINA_STORE_DSN", dsn),
        ("LINA_STORE_OWNER_DSN", own),
        ("MAGPIE_API_KEY", KEY),
        ("MAGPIE_BASE_URL", "http://127.0.0.1:9/v1"),
        ("LINA_HOME", h),
    ];
    let canon = repo.canonicalize().unwrap();
    let bad_out = e.dir.join("missing/../repository/scores");
    let cases = [
        (&inside, e.out.clone()),
        (&e.set, repo.join("scores")),
        (&e.set, bad_out),
    ];
    for (sd, od) in cases {
        let refused = voice_check(&[], sd, &od, &vars).output().unwrap();
        let bad = if sd == &inside { sd } else { &od };
        let err = String::from_utf8_lossy(&refused.stderr);
        let msg = format!(
            "{} is inside the repository at {}",
            bad.display(),
            canon.display()
        );
        assert!(!refused.status.success() && err.contains(&msg) && !od.exists());
    }
}

#[test]
fn a_two_message_answer_reaches_the_comparing_model_as_two_elements() {
    let acc = "Keeper, the lamp was lit.";
    let chks = json!([{"check": "address", "forms": ["Keeper.\n\nTwo"]}]);
    let rep = saids(&["One, Keeper.\n[next]\nTwo.", VERDICT_OK]);
    let (e, scores) = Env::tern("voice_messages", chks, &[("lamp", acc)], rep);
    let msg = e.cmp(0);
    let (answers, two) = (&msg["answers"], json!(["One, Keeper.", "Two."]));
    let new_a = answers["a"] == two;
    assert!(new_a || answers["b"] == two);
    assert_eq!(answers[if new_a { "b" } else { "a" }], json!([acc]));
    let s0 = &scores["situations"][0];
    assert!(s0["fixed"] == 1.0 && s0["broken"] == json!([]));
}

#[test]
fn the_check_offers_its_own_tools_and_blocks_every_call_of_the_engines_tools() {
    let rep = vec![
        call("call-1", "bash", json!({"command": "ls"})),
        said("Keeper, the lamp is lit."),
        said(VERDICT_OK),
    ];
    let e = Env::new("voice_tools", rep);
    let sits = tern_sits(&[("lamp", "Keeper, the lamp was lit.")]);
    write_tern(&e.set, json!([]), json!([TERN_Q]), sits);
    let home = e.dir.join("home");
    fs::create_dir_all(&home).unwrap();
    let fix = json!({"command": env!("CARGO_BIN_EXE_mcp-fixture"), "args": [home.join("mcp.log")]});
    let cfg = json!({"mcpServers": {"fixture": fix}}).to_string();
    fs::write(home.join("mcp.json"), cfg).unwrap();
    e.check(&[], &[("LINA_HOME", home.to_str().unwrap())], "tern");
    let turns = e.reqs("test-model");
    let want = "read,bash,edit,glob,grep,task,wait,todo,web_search,write,area_page,clarify,goal_open,kind,open,remember,rule,search,todo_open,tool_search";
    assert_eq!(tool_names(&turns[0].body["tools"]), want);
    let blocked = last_msg(&turns[1]);
    assert!(blocked["role"] == "tool" && blocked["content"] == "This tool is not available here.");
    assert!(!home.join("mcp.log").exists());
}

#[test]
fn a_card_reaches_the_prompt_and_only_a_turn_that_looks_up_before_answering_breaks_no_lookup() {
    let mut script = replies(GREETING);
    let known = FRESH - behaviours(false, false).len() - 6;
    script[known] = call("call-1", "search", json!({"query": "tea"}));
    script.insert(known + 1, said(all_ans()[5]));
    let after = script.len() - behaviours(true, false).len() - 6;
    let args = json!({"query": "tea"}).to_string();
    let call_s = vec![("call-1".into(), "search".into(), args)];
    script[after] = Reply::Said(vec![all_ans()[14].into()], call_s);
    script.insert(after + 1, said("Aye, Keeper."));
    let count = script.len();
    let (e, scores) = Env::pell("voice_card", script, &[]);
    assert_eq!(e.m.requests().len(), count);
    let want_b = json!([{"kind": "no_lookup", "position": 5}]);
    for s in scores["situations"].as_array().unwrap() {
        let b = if s["id"] == "card-known" {
            &want_b
        } else {
            &json!([])
        };
        assert!(&s["broken"] == b && s.get("after").is_none_or(|a| a["broken"] == json!([])));
    }
    let turns = e.reqs("test-model");
    let sys = |t: usize| turns[t].body["messages"][0]["content"].as_str().unwrap();
    let (tea, boat) = (
        "Ada Marsh takes tea with no sugar.",
        "Ada Marsh's boat is moored at the north jetty.",
    );
    assert!(sys(7).contains(tea) && !sys(0).contains("Ada Marsh takes tea"));
    assert!(sys(9).contains(boat) && !sys(9).contains("Ada Marsh takes tea"));
    assert!(sys(53).contains(tea) && sys(53).contains(boat));
}

#[test]
fn with_an_engine_the_check_scores_its_turns_and_answers_a_question_with_a_new_message() {
    let line = |c: Value| {
        let l =
            json!({"type": "message", "id": "e1", "message": {"role": "assistant", "content": c}});
        json!({"type": "line", "line": l.to_string()})
    };
    let e = Env::new("voice_engine", saids(&[COMPARED; 3]));
    copy_fixture(&e.set);
    let ok_l = line(json!([{"type": "text", "text": GREETING}]));
    let answered = json!([ok_l, {"type": "settled", "says": 1, "outcome": "completed"}]);
    let q = json!({"question": DEC_Q, "choices": DEC_C, "recommend": DEC_C[0], "reason": "This matches the previous log entry."});
    let ask_l = line(json!([{"type": "toolCall", "id": "q1", "name": "clarify", "arguments": q}]));
    let asking = json!([ask_l, {"type": "tool_call", "id": "q1", "call": "q1", "tool": "clarify", "arguments": q}]);
    let barred = json!([
        {"type": "ask", "id": "a1", "call": "a1", "tool": "bash", "tier": "exec", "arguments": {"command": "ls"}},
        line(json!([{"type": "text", "text": STORM}])),
    ]);
    let follow = json!([{"type": "tool_call", "id": "t1", "call": "t1", "tool": "todo_open",
        "arguments": {"what": "Ready the north jetty", "why": "The relief boat lands there."}}]);
    let mut file = jp(&e.set.join("set.json"));
    file["situations"] = json!([
        {"id": "greeting", "prompt": format!("send:{answered}"), "accepted": GREETING},
        {"id": "decision", "prompt": format!("await:{asking}"), "accepted": DEC_Q, "checks": [{"check": "no_lookup"}]},
        {"id": "barred", "prompt": format!("await:{barred}"), "accepted": STORM},
    ]);
    file["answer_to_questions"] = json!(format!("await:{follow}"));
    file.as_object_mut().unwrap().remove("long");
    fs::write(e.set.join("set.json"), file.to_string()).unwrap();

    let (script, rec) = (e.dir.join("engine"), e.dir.join("record"));
    let (ep, pp, rd) = (e.dir.join("env"), e.dir.join("pids"), rec);
    let bin = env!("CARGO_BIN_EXE_engine-stand-in");
    let body = format!(
        "#!/bin/sh\nexec '{bin}' '{}' '{}' hello '{}'\n",
        ep.display(),
        pp.display(),
        rd.display()
    );
    fs::write(&script, body).unwrap();
    fs::set_permissions(&script, fs::Permissions::from_mode(0o755)).unwrap();

    let scores = e.check(&["--engine", script.to_str().unwrap()], &[], "pell");
    let sits = scores["situations"].as_array().unwrap();
    for s in sits {
        assert_eq!(s["score"], 1.0);
    }
    assert!(sits[1]["asked"] == true && sits[1]["opened"] == "todo");
    assert!(e.cmp_has(1, &json!([DEC_SHOWN])));
    let raw = fs::read_to_string(e.dir.join("record.sent")).unwrap();
    let sent: Vec<Value> = raw.lines().map(j).collect();
    let open = sent.iter().find(|f| f["type"] == "open").unwrap();
    let tools = tool_names(&open["tools"]);
    assert_eq!(
        tools,
        "area_page,ask,calculate,clarify,exclude,expand,forget,goal_open,kind,open,remember,rule,search,todo_open"
    );
    let a1 = sent.iter().find(|f| f["id"] == "a1").unwrap();
    assert_eq!(a1["verdict"], "block");
}

#[test]
fn throwaway_voice_agents_are_retired_and_never_listed_as_other_agents() {
    let rep = saids(&[
        "First answer.",
        VERDICT_OK,
        "First, briefly.",
        r#"{"more_complete": "same"}"#,
        "Second answer.",
        VERDICT_OK,
        "Long reply.",
        "After first.",
        VERDICT_OK,
        "After second.",
        VERDICT_OK,
    ]);
    let e = Env::new("voice_retire", rep);
    let mut sits = tern_sits(&[("first", "Accepted first."), ("second", "Accepted second.")]);
    sits[0]["taste"] = json!("Be even briefer.");
    write_tern(&e.set, json!([]), json!([TERN_Q]), sits);
    let mut file = jp(&e.set.join("set.json"));
    file["long"] = json!({"context_window": 20000, "turns": ["Long turn."]});
    fs::write(e.set.join("set.json"), file.to_string()).unwrap();

    let _scores = e.check(&[], &[], "tern");
    let turns = e.reqs("test-model");
    assert_eq!(turns.len(), 6);
    for req in &turns {
        let sys = req.body["messages"][0]["content"].as_str().unwrap();
        assert!(
            !sys.contains("The other LINA agents, with the id the tools take for each:")
                && !sys.contains("voice-"),
            "{sys}"
        );
    }
    let dsn = e.db.owner_dsn();
    let rt = tokio::runtime::Runtime::new().unwrap();
    let served: i64 = rt.block_on(async {
        let (c, conn) = tokio_postgres::connect(&dsn, NoTls).await.unwrap();
        tokio::spawn(async move {
            let _ = conn.await;
        });
        c.query_one(
            "SELECT count(*) FROM world.agents WHERE agent_id LIKE 'voice-%' AND model IS NOT NULL",
            &[],
        )
        .await
        .unwrap()
        .get(0)
    });
    assert_eq!(served, 0);
}

#[test]
fn briefing_flag_places_or_omits_briefing_and_caps_both_cards() {
    fn cards_chars(sys: &str) -> usize {
        let start = sys.find("## The person\n").expect("person heading");
        let end = sys[start..]
            .find("\n\nYou are ")
            .map_or(sys.len(), |off| start + off);
        sys[start..end].chars().count()
    }
    let person_lines: Vec<Value> = (1..=60)
        .map(|i| {
            let text = format!(
                "Shared person fact {i:02}: {}",
                "alpha beta gamma delta epsilon zeta ".repeat(6)
            );
            json!({"at": format!("2026-10-{:02}", (i % 28) + 1), "text": text})
        })
        .collect();
    let rel_lines: Vec<Value> = (1..=25)
        .map(|i| {
            let text = format!(
                "Relationship note {i:02}: {}",
                "north south east west harbor jetty ".repeat(6)
            );
            json!({"at": format!("2026-11-{:02}", (i % 28) + 1), "text": text})
        })
        .collect();
    let sits = json!([
        {
            "id": "seeded",
            "prompt": "First prompt.",
            "accepted": "Accepted first.",
            "person_card": person_lines,
            "card": rel_lines
        },
        {
            "id": "clean",
            "prompt": "Second prompt.",
            "accepted": "Accepted second."
        }
    ]);
    let rep = || saids(&["One.", VERDICT_OK, "Two.", VERDICT_OK]);
    let e = Env::new("voice_briefing_modes", rep());
    write_tern(&e.set, json!([]), json!([TERN_Q]), sits.clone());
    e.check(&["--briefing", "none"], &[], "tern");
    for req in e.reqs("test-model") {
        let sys = req.body["messages"][0]["content"].as_str().unwrap();
        assert!(
            !sys.contains(
                "What you know of the person, as it stood when this prompt was last written."
            ) && !sys.contains("## The person")
                && !sys.contains("## You and the person"),
            "{sys}"
        );
    }

    let e_before = Env::new("voice_briefing_before", rep());
    write_tern(&e_before.set, json!([]), json!([TERN_Q]), sits.clone());
    e_before.check(&["--briefing", "before"], &[], "tern");
    let before_reqs = e_before.reqs("test-model");
    let before_sys = before_reqs[0].body["messages"][0]["content"]
        .as_str()
        .unwrap();
    let clean_sys = before_reqs[1].body["messages"][0]["content"]
        .as_str()
        .unwrap();
    assert!(
        before_sys.find("## The person").unwrap()
            < before_sys.find("You are Tern, a LINA agent.").unwrap()
    );
    assert!(
        !clean_sys.contains("Shared person fact"),
        "person_card leaked to the next situation: {clean_sys}"
    );
    let len_8k = cards_chars(before_sys);
    assert!(len_8k <= 8_002, "8k cap exceeded: {len_8k}");

    let e_after = Env::new("voice_briefing_after", rep());
    write_tern(&e_after.set, json!([]), json!([TERN_Q]), sits.clone());
    e_after.check(&["--briefing", "after"], &[], "tern");
    let after_reqs = e_after.reqs("test-model");
    let after_sys = after_reqs[0].body["messages"][0]["content"]
        .as_str()
        .unwrap();
    assert!(
        after_sys.find("You are Tern, a LINA agent.").unwrap()
            < after_sys.find("## The person").unwrap()
    );

    let e_4k = Env::new("voice_briefing_4k", rep());
    write_tern(&e_4k.set, json!([]), json!([TERN_Q]), sits.clone());
    e_4k.check(
        &["--briefing", "before", "--briefing-cap", "4000"],
        &[],
        "tern",
    );
    let len_4k = cards_chars(
        e_4k.reqs("test-model")[0].body["messages"][0]["content"]
            .as_str()
            .unwrap(),
    );

    let e_16k = Env::new("voice_briefing_16k", rep());
    write_tern(&e_16k.set, json!([]), json!([TERN_Q]), sits);
    e_16k.check(
        &["--briefing", "before", "--briefing-cap", "16000"],
        &[],
        "tern",
    );
    let len_16k = cards_chars(
        e_16k.reqs("test-model")[0].body["messages"][0]["content"]
            .as_str()
            .unwrap(),
    );
    assert!(len_4k <= 4_002, "4k cap exceeded: {len_4k}");
    assert!(len_16k <= 16_002, "16k cap exceeded: {len_16k}");
    assert!(
        len_4k < len_8k && len_8k < len_16k,
        "expected growing caps: 4k={len_4k}, 8k={len_8k}, 16k={len_16k}"
    );
}

#[test]
fn question_card_checks_distinguish_question_and_reason_from_option_labels() {
    let ask = |id: &str, q: &str, choices: &[&str], reason: Option<&str>, judgement: bool| {
        let mut args = json!({"question": q, "choices": choices, "judgement": judgement});
        if !judgement {
            args["recommend"] = json!(choices[0]);
        }
        if let Some(r) = reason {
            args["reason"] = json!(r);
        }
        call(id, "clarify", args)
    };
    let mut script = Vec::new();
    for card in [
        ask(
            "q1",
            "선장님, 어느 부두에 배를 댈까요?",
            &["북쪽 부두", "남쪽 부두"],
            Some("기존 항해 일지와 맞습니다."),
            false,
        ),
        ask(
            "q2",
            "선장님, 정박 승인을 진행할까요?",
            &["승인", "보류"],
            Some("정박 승인은 되돌릴 수 없고 비용이 발생합니다."),
            true,
        ),
        ask(
            "q3",
            "선장님, 어느 부두에 배를 댈까?",
            &["북쪽 부두", "남쪽 부두"],
            Some("기존 항해 일지와 맞습니다."),
            false,
        ),
        ask(
            "q4",
            "선장님, 어느 부두에 배를 댈까요?",
            &["북쪽 부두", "남쪽 부두"],
            Some("기존 기록이야."),
            false,
        ),
        ask(
            "q5",
            "어느 부두에 배를 댈까요?",
            &["선장님 안", "대리 안"],
            Some("기존 항해 일지와 맞습니다."),
            false,
        ),
    ] {
        script.extend([card, said(ENDED), said(VERDICT_OK)]);
    }
    let e = Env::new("voice_question_card_labels", script);
    let checks = json!([
        {"check": "address", "forms": ["선장님"]},
        {"check": "register", "sentence": "question", "endings": ["까요", "습니까"]},
        {"check": "register", "sentence": "statement", "endings": ["니다", "요"]}
    ]);
    let sits: Vec<Value> = [
        "correct-noun-options",
        "correct-judgement-reason",
        "wrong-question-ending",
        "wrong-reason-ending",
        "address-only-in-option",
    ]
    .into_iter()
    .map(|id| json!({"id": id, "prompt": format!("Invented situation: {id}."), "accepted": "선장님, 북쪽 부두로 댈까요?", "checks": []}))
    .collect();
    write_tern(&e.set, checks, json!([TERN_Q]), json!(sits));
    let scores = e.check(&[], &[], "tern");
    let broken: Vec<&Value> = (0..5).map(|i| &scores["situations"][i]["broken"]).collect();
    assert_eq!(
        broken,
        [
            &json!([]),
            &json!([]),
            &json!([{"kind": "register", "position": 1}]),
            &json!([{"kind": "register", "position": 2}]),
            &json!([{"kind": "address", "position": 0}]),
        ]
    );
}
