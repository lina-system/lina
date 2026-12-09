//! plan: the goal session's change of its plan. It adds tasks, drops planned ones with the reason, records its
//! decisions with their tier and whose they are, and the session's line on the goal, in one commit. An agent's tier-2
//! decision is also its notice to the person. A task handed to another agent opens
//! that agent's linked goal in the same commit, with its card in the app conversation of the agent that plans. It writes
//! no message with words: the plan is the goal's items, and what the session says of it is its own reply.

use std::path::Path;

use serde::Deserialize;
use serde_json::{Value, json};
use tokio_postgres::Row;
use uuid::Uuid;

use super::{Entry, Needs, Sharing, Step, Tools};
use crate::goal;
use crate::point;
use crate::run_skills;
use crate::skills;
use crate::store::{self, AgentId, StoreError, Transaction};
use crate::talk;
use crate::work::secrets::{self, Secrets, SecretsError, Vault};
use crate::work::{self, Content, Decision, NewTask, Notice, Origin, TaskId, TaskKind};

/// Every result is the added tasks' numbers, titles and linked goals, or one short refusal.
const BUDGET: usize = 4_000;

/// The added tasks, in plan order, each handed one with its linked goal.
const ADDED: &str = "SELECT t.n, t.title, g.goal_id
    FROM work.tasks t LEFT JOIN work.goals g ON g.task_id = t.task_id
    WHERE t.task_id = ANY($1) ORDER BY t.n";

/// The tools a joined machine offers as proven: the runner lists only those that passed their proof run. A `tools`
/// that is not an object lists none.
const PROVEN: &str = "SELECT DISTINCT k FROM work.machines m,
        jsonb_object_keys(CASE WHEN jsonb_typeof(m.tools) = 'object' THEN m.tools ELSE '{}' END) AS k
    WHERE m.removed_at IS NULL AND m.token_sha256 IS NOT NULL
    ORDER BY k";

/// The person's message a decision of theirs cites: the one named, when it is in the goal's conversation, points at
/// the goal, or opened it; else the person's latest message of the turn.
const CITED: &str = "SELECT message_id FROM memory.messages
    WHERE agent_id = $1 AND role = 'user' AND speaker = 'owner'
      AND CASE WHEN $2::bigint IS NULL THEN turn_id = $3
          ELSE message_id = $2 AND (conversation_id = $4 OR native #>> '{ref,id}' = $5 OR native -> 'opened' ? $5) END
    ORDER BY message_id DESC LIMIT 1";

const UNCITED: &str = "a decided entry by the person needs the message they said it in: give its id from the digest, \
    or leave message out when it is their message of this turn; a choice they did not say is yours";

#[derive(Deserialize)]
struct Arguments {
    #[serde(default)]
    add: Vec<Add>,
    #[serde(default)]
    drop: Vec<Removal>,
    #[serde(default)]
    decided: Vec<Decided>,
    line: Option<String>,
}

#[derive(Deserialize)]
struct Add {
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
    needs: Value,
    #[serde(default)]
    secrets: Vec<secrets::Entry>,
}

#[derive(Deserialize)]
#[serde(rename_all = "lowercase")]
enum AddKind {
    Code,
    Other,
}

#[derive(Deserialize)]
struct Removal {
    task: i32,
    why: String,
}

/// A decision the session records; one with no tier does not deserialise, so plan refuses it. The agent's tier-3
/// choice carries what it rests on and what changes if it is wrong in `why`; a lower tier keeps none. The person's cites their message, `message` or,
/// left out, their latest of this turn.
#[derive(Deserialize)]
struct Decided {
    said: String,
    tier: i16,
    why: Option<String>,
    #[serde(default)]
    by: By,
    message: Option<i64>,
}

#[derive(Clone, Copy, Default, Deserialize, PartialEq)]
#[serde(rename_all = "lowercase")]
enum By {
    #[default]
    Agent,
    Person,
}

pub fn register(tools: &mut Tools, needs: &Needs) {
    let (store, agent, conversation, turn, home, role, vault) = (
        needs.services.store.clone(),
        needs.agent.clone(),
        needs.conversation,
        needs.turn.id,
        needs.services.home.clone(),
        needs.role.to_owned(),
        needs.services.secrets.clone(),
    );
    tools.register(
        "plan",
        Entry {
            description: "Change the goal's plan: add tasks, drop planned ones, record what is decided, and set your \
                one line on where the goal stands. Plan in stages: add what can start now, and plan the next stage \
                when you are woken with nothing pending. A task starts by itself once every task in its `after` is \
                done. Name a task's skills from the [LINA skills] note; a name that is not in that note is refused, and no \
                run is made. A subagent task names no skills and no needs. A task whose run needs a credential names \
                the vault item in `secrets`, never its value. Give at least one of add, drop, decided or line."
                .to_owned(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "add": {
                        "type": "array",
                        "description": "New tasks, numbered after the goal's last one in this order",
                        "items": {
                            "type": "object",
                            "properties": {
                                "title": {"type": "string", "description": "A short title of the task"},
                                "purpose": {"type": "string", "description": "What the task is for, in the person's words, apart from the check in done_when"},
                                "done_when": {"type": "string", "description": "What a check can decide the task by, e.g. 'the tests in the pull request pass' or 'RESULT.md names report.md, which lists five vendors'"},
                                "kind": {"type": "string", "enum": ["code", "other"], "description": "'code' for commits on a branch of a repository, checked by its forge; 'other' for anything else, proven by the RESULT.md of its run and the files it names"},
                                "repo": {"type": "string", "description": "The repository of a code task, as the work machine clones it with git: a URL or a path, e.g. 'https://example.com/owner/name.git'. A bare 'owner/name' is not cloneable"},
                                "base": {"type": "string", "description": "The branch a code task starts from; the default branch when left out"},
                                "brief": {"type": "string", "description": "Everything the worker needs, since it reads nothing else: what to do, where, and what to leave"},
                                "skills": {"type": "array", "items": {"type": "string"}, "description": "Folder names from the [LINA skills] note. A subagent task names none. A name that is not in that note is refused, and no run is made"},
                                "tool": {"type": "string", "description": "The tool that must run it, one a joined machine offers as proven, e.g. 'claude'; 'subagent' for a short look-up; left out, the machine that takes it chooses"},
                                "agent": {"type": "string", "description": "The id of another agent that takes this part as a goal of its own; only with kind 'other', and with no tool or after"},
                                "after": {"type": "array", "items": {"type": "integer"}, "description": "The numbers of the tasks that must be done first"},
                                "needs": {
                                    "type": "object",
                                    "description": "What the machine that runs it must have; left out, any machine. Not on a subagent task or a handed part",
                                    "properties": {
                                        "os": {"type": "string", "enum": ["linux", "macos"]},
                                        "memory": {"type": "integer", "description": "The least memory of the machine, in MiB"},
                                        "gpu_memory": {"type": "integer", "description": "The least memory of the one GPU the run holds, in MiB"},
                                        "permissions": {"type": "array", "items": {"type": "string", "enum": ["screen_recording", "accessibility"]}},
                                        "steady": {"type": "boolean", "description": "true for a run of hours: a machine that does not go away or restart without warning"},
                                        "fast_link": {"type": "boolean", "description": "true for work that moves large files"}
                                    },
                                    "additionalProperties": false
                                },
                                "secrets": {
                                    "type": "array",
                                    "description": "The vault items the run needs, by name; its tool reads each value from a variable. Not on a subagent task or a part handed to an agent",
                                    "items": {
                                        "type": "object",
                                        "properties": {
                                            "item": {"type": "string", "description": "The item's title in the vault"},
                                            "field": {"type": "string", "description": "The field's label in the item, e.g. 'password'"},
                                            "env": {"type": "string", "description": "The variable the tool reads the value from, in capital letters, digits and _, e.g. 'SERVICE_TOKEN'"},
                                            "file": {"type": "boolean", "description": "true when the program wants a key file: the variable then holds the path of a file that holds the value"}
                                        },
                                        "required": ["item", "field", "env"]
                                    }
                                }
                            },
                            "required": ["title", "purpose", "done_when", "kind", "brief"]
                        }
                    },
                    "drop": {
                        "type": "array",
                        "description": "Planned tasks to drop; a dropped task never runs, and its run on the way is cancelled",
                        "items": {
                            "type": "object",
                            "properties": {
                                "task": {"type": "integer", "description": "The task's number"},
                                "why": {"type": "string", "description": "Why it is dropped"}
                            },
                            "required": ["task", "why"]
                        }
                    },
                    "decided": {
                        "type": "array",
                        "description": "What is now decided, one fact each, kept for every later turn as yours or the person's",
                        "items": {
                            "type": "object",
                            "properties": {
                                "said": {"type": "string", "description": "The decision in one sentence"},
                                "tier": {"type": "integer", "enum": [1, 2, 3], "description": "1: yours by itself (wording, small fixes, the how); 2: worth noting and easy to undo, and the core tells the person `said` as a notice; 3: the person's ground (money, people outside, what cannot be undone, what a thing is)"},
                                "why": {"type": "string", "description": "What your tier-3 decision rests on and what changes if it is wrong, in one or two sentences; the person reads it when the goal ends. Required for your tier 3, none otherwise"},
                                "by": {"type": "string", "enum": ["agent", "person"], "description": "agent, the default: your choice. person: the person said it"},
                                "message": {"type": "integer", "description": "With by person, the id of the person's message it was said in, as the digest gives it; left out, their message of this turn"}
                            },
                            "required": ["said", "tier"]
                        }
                    },
                    "line": {"type": "string", "description": "One sentence on where the goal stands, in the person's terms and language, which the person sees on it; name no tool, machine, path or command"}
                }
            }),
            step: Step::Goal,
            preview: Box::new(|args| {
                let count = |key: &str| args[key].as_array().map_or(0, Vec::len);
                format!("+{} -{}", count("add"), count("drop"))
            }),
            sharing: Box::new(|_| Sharing {
                paths: Vec::new(),
                writes: true,
            }),
            budget: Some(BUDGET),
            ask: Box::new(|_| None),
            body: Box::new(move |args, _, _, _| {
                let (store, agent, home, role, vault) = (
                    store.clone(),
                    agent.clone(),
                    home.clone(),
                    role.clone(),
                    vault.clone(),
                );
                Box::pin(async move {
                    let arguments = match serde_json::from_value::<Arguments>(args) {
                        Ok(arguments) => arguments,
                        Err(error) => return json!({"error": format!("plan arguments: {error}")}),
                    };
                    let mut add = match tasks(&arguments.add) {
                        Ok(add) => add,
                        Err(refusal) => return json!({"error": refusal}),
                    };
                    if let Some(refusal) = refused(&arguments) {
                        return json!({"error": refusal});
                    }
                    if let Some(refusal) = subagent_extras(&add) {
                        return json!({"error": refusal});
                    }
                    if let Some(name) = unindexed(&home, &role, &add) {
                        return json!({"error": format!("the skill {name} is not in the index")});
                    }
                    if let Err(refusal) = join_skills(&home, &role, &mut add) {
                        return json!({"error": refusal});
                    }
                    if let Some(refusal) = unlisted(vault.as_deref(), &add).await {
                        return json!({"error": refusal});
                    }
                    store
                        .scoped(&agent, async |transaction| {
                            change(transaction, conversation, turn, &arguments, &add).await
                        })
                        .await
                        .unwrap_or_else(|error| json!({"error": store::stored(error)}))
                })
            }),
        },
    );
}

/// Applies the change in one commit. Returns the added tasks with their numbers.
async fn change(
    transaction: &Transaction<'_>,
    conversation: Uuid,
    turn: Uuid,
    arguments: &Arguments,
    add: &[NewTask],
) -> Result<Value, StoreError> {
    let Some(goal) = goal::of_conversation(transaction, conversation).await? else {
        return Ok(json!({"error": "this conversation holds no goal"}));
    };
    if goal.state != "open" {
        return Ok(
            json!({"error": format!("the goal is {}: resume it with goal_set first", goal.state)}),
        );
    }
    let mut dropped = Vec::new();
    for removal in &arguments.drop {
        let Some(task) = goal::task(transaction, goal.id, removal.task).await? else {
            return Ok(json!({"error": format!("the goal has no task {}", removal.task)}));
        };
        dropped.push((task, removal.why.as_str()));
    }
    // A refused call still commits, so every refusal comes before the plan changes.
    if let Some(refusal) = unproven(transaction, add).await? {
        return Ok(json!({"error": refusal}));
    }
    let takers = match takers(transaction, &goal.agent, add).await? {
        Ok(takers) => takers,
        Err(refusal) => return Ok(json!({"error": refusal})),
    };
    let mut cited = Vec::new();
    for decided in &arguments.decided {
        if decided.by == By::Agent {
            cited.push(None);
            continue;
        }
        let row = transaction
            .query_opt(
                CITED,
                &[
                    &goal.agent.as_str(),
                    &decided.message,
                    &turn,
                    &conversation.to_string(),
                    &goal.id.0.to_string(),
                ],
            )
            .await?;
        let Some(row) = row else {
            return Ok(json!({"error": UNCITED}));
        };
        cited.push(Some(row.get::<_, i64>(0)));
    }
    let added = work::plan_change(transaction, goal.id, add, &dropped).await?;
    for ((task, taker), id) in add.iter().zip(&takers).zip(&added) {
        if let Some(taker) = taker {
            hand(transaction, &goal.agent, taker, *id, task).await?;
        }
    }
    for (decided, message) in arguments.decided.iter().zip(cited) {
        let mut decision = chosen(&decided.said, Some(decided.tier));
        match (message, decided.tier) {
            (Some(message), _) => {
                decision.origin = Origin::Person;
                decision.message = Some(message);
            }
            (None, 2) => {
                let notice = Notice::Word(&decided.said);
                work::notice_add(transaction, &goal.agent, notice, Some(goal.id.0)).await?;
            }
            (None, 3) => decision.why = decided.why.as_deref(),
            (None, _) => {}
        }
        work::decision_add(transaction, goal.id, decision).await?;
    }
    if let Some(line) = &arguments.line {
        work::line_set(transaction, goal.id.0, line).await?;
    }
    let added: Vec<Uuid> = added.iter().map(|task| task.0).collect();
    let tasks: Vec<Value> = transaction
        .query(ADDED, &[&added])
        .await?
        .iter()
        .map(|row| {
            let mut task = json!({"n": row.get::<_, i32>(0), "title": row.get::<_, &str>(1)});
            if let Some(linked) = row.get::<_, Option<Uuid>>(2) {
                task["goal"] = json!(linked);
            }
            task
        })
        .collect();
    Ok(json!({"tasks": tasks}))
}

/// The refusal of the first task whose tool no joined machine offers as proven, so no run waits on a tool none can
/// run. A subagent runs in the core.
async fn unproven(
    transaction: &Transaction<'_>,
    add: &[NewTask],
) -> Result<Option<String>, StoreError> {
    let named: Vec<&str> = add
        .iter()
        .filter_map(|task| task.tool.as_deref())
        .filter(|tool| *tool != "subagent")
        .collect();
    if named.is_empty() {
        return Ok(None);
    }
    let proven: Vec<String> = transaction
        .query(PROVEN, &[])
        .await?
        .iter()
        .map(|row| row.get(0))
        .collect();
    let missing = named
        .into_iter()
        .find(|tool| !proven.iter().any(|offered| offered == tool));
    Ok(missing.map(|tool| {
        let offered = if proven.is_empty() {
            "none".to_owned()
        } else {
            proven.join(", ")
        };
        format!(
            "no joined machine offers the tool {tool} as proven; the proven tools: {offered}. Name one of them, \
             or leave tool out"
        )
    }))
}

/// A decision of the goal's session or of the agent that hands it a part.
fn chosen(sentence: &str, tier: Option<i16>) -> Decision<'_> {
    Decision {
        content: Content::Sentence(sentence),
        origin: Origin::Agent,
        tier,
        todo: None,
        message: None,
        why: None,
    }
}

/// The agent a part is handed to, with what its linked goal and card are made of.
struct Taker {
    agent: AgentId,
    row: Row,
    /// The app conversation of the agent that hands the part.
    chat: Uuid,
}

/// The taker of each new task, in order, None for a task that is not handed; or the refusal of the first part the goal
/// cannot hand. An agent's row is its own, so it is read as that agent.
async fn takers(
    transaction: &Transaction<'_>,
    own: &AgentId,
    add: &[NewTask],
) -> Result<Result<Vec<Option<Taker>>, String>, StoreError> {
    let mut takers = Vec::new();
    for task in add {
        let TaskKind::Other { doer: Some(agent) } = &task.kind else {
            takers.push(None);
            continue;
        };
        if agent == own {
            return Ok(Err(
                "you cannot hand a part to yourself: plan it with no agent".to_owned(),
            ));
        }
        store::scope(transaction, agent).await?;
        let row = talk::agent(transaction, agent).await?;
        store::scope(transaction, own).await?;
        let Some(row) = row else {
            let served: Vec<String> = work::agents(transaction)
                .await?
                .into_iter()
                .filter(|agent| agent.model.is_some())
                .map(|agent| agent.id)
                .collect();
            return Ok(Err(format!(
                "the core serves no agent '{}'; it serves: {}",
                agent.as_str(),
                served.join(", ")
            )));
        };
        let Some(chat) = goal::chat(transaction, own).await? else {
            return Ok(Err(goal::UNSERVED.to_owned()));
        };
        takers.push(Some(Taker {
            agent: agent.clone(),
            row,
            chat,
        }));
    }
    Ok(Ok(takers))
}

/// Opens the taker's linked goal for the handed task, written as the taker's own rows, and the goal's one card in the
/// app conversation of the agent that hands it. The brief is the goal's direction and the done condition its first
/// decision, both in the handing agent's words. Its purpose is none, and it is given no area.
async fn hand(
    transaction: &Transaction<'_>,
    own: &AgentId,
    taker: &Taker,
    id: TaskId,
    task: &NewTask,
) -> Result<(), StoreError> {
    store::scope(transaction, &taker.agent).await?;
    let linked = goal::open(
        transaction,
        &taker.agent,
        &taker.row,
        &task.title,
        &task.brief,
        Some(id),
        None,
        None,
    )
    .await?;
    work::decision_add(transaction, linked, chosen(&task.done_when, None)).await?;
    store::scope(transaction, own).await?;
    point::card(transaction, taker.chat, linked.0).await?;
    Ok(())
}

/// The new tasks the table takes, or the refusal of the first it would not.
fn tasks(add: &[Add]) -> Result<Vec<NewTask>, String> {
    add.iter()
        .map(|task| {
            if task.title.trim().is_empty()
                || task.purpose.trim().is_empty()
                || task.done_when.trim().is_empty()
            {
                return Err("every task needs a title, a purpose and a done_when".to_owned());
            }
            let needs = match &task.needs {
                Value::Null => work::Needs::default(),
                needs => serde_json::from_value::<work::Needs>(needs.clone())
                    .map_err(|error| format!("the needs of '{}': {error}", task.title))?,
            };
            if task.agent.is_some() {
                if matches!(task.kind, AddKind::Code) {
                    return Err(format!(
                        "only a part of kind other is handed to an agent, and '{}' is code",
                        task.title
                    ));
                }
                if task.tool.is_some() || !task.after.is_empty() {
                    return Err("a handed part takes no tool or after; hand a part when it can start: plan it in a \
                         later stage"
                        .to_owned());
                }
                if !needs.is_empty() {
                    return Err(format!(
                        "the part '{}' is handed to an agent and takes no needs",
                        task.title
                    ));
                }
            }
            if !task.secrets.is_empty()
                && (task.agent.is_some() || task.tool.as_deref() == Some("subagent"))
            {
                return Err(format!(
                    "the task '{}' is a subagent or a handed part and takes no secrets",
                    task.title
                ));
            }
            if let Some(entry) = task.secrets.iter().find(|entry| !variable(&entry.env)) {
                return Err(format!(
                    "a secret's env is a variable name of capital letters, digits and _, and '{}' is not",
                    entry.env
                ));
            }
            let kind = match (&task.kind, &task.repo) {
                (AddKind::Code, Some(repo)) => TaskKind::Code {
                    repo: repo.clone(),
                    base: task.base.clone(),
                },
                (AddKind::Code, None) => {
                    return Err(format!("the code task '{}' needs a repo", task.title));
                }
                (AddKind::Other, _) => TaskKind::Other {
                    doer: task.agent.as_deref().map(AgentId::new),
                },
            };
            Ok(NewTask {
                title: task.title.clone(),
                purpose: task.purpose.clone(),
                done_when: task.done_when.clone(),
                kind,
                brief: task.brief.clone(),
                skills: task.skills.clone(),
                tool: task.tool.clone(),
                after: task.after.clone(),
                needs: work::TaskNeeds::planned(needs, task.tool.as_deref())
                    .map_err(|refusal| format!("the needs of '{}': {refusal}", task.title))?,
                secrets: task.secrets.clone(),
            })
        })
        .collect()
}

/// Whether an entry's env may be `name`, which becomes a variable name and a file name on the work machine.
fn variable(name: &str) -> bool {
    !name.is_empty()
        && name
            .bytes()
            .all(|byte| byte.is_ascii_uppercase() || byte.is_ascii_digit() || byte == b'_')
}

/// The refusal of the first title the vault does not answer for, in the vault's own words, and with no vault the one of
/// secrets off. The claim reads each title again, since the vault may change before then.
async fn unlisted(vault: Option<&Vault>, add: &[NewTask]) -> Option<String> {
    let mut asked: Vec<&str> = Vec::new();
    for entry in add.iter().flat_map(|task| &task.secrets) {
        if asked.contains(&entry.item.as_str()) {
            continue;
        }
        asked.push(&entry.item);
        let Some(vault) = vault else {
            return Some(SecretsError::Off.to_string());
        };
        if let Err(error) = vault.list(Some(&entry.item)).await {
            return Some(error.to_string());
        }
    }
    None
}

/// The first skill name the worker is not given. The list is the one the [LINA skills] note gives a goal turn, so a name the
/// session was not shown never becomes a task and no run is made.
fn unindexed(home: &Path, role: &str, add: &[NewTask]) -> Option<String> {
    let names: Vec<&str> = add
        .iter()
        .flat_map(|task| task.skills.iter().map(String::as_str))
        .collect();
    skills::missing(home, role, &names)
}

/// Joins each task's needs, already joined with its tool's row, with those its skills name. A refused join refuses the plan. Skills the core cannot give
/// leave the task unjoined, so the claim joins it first and ends the run as it ends one whose skill is missing.
fn join_skills(home: &Path, role: &str, add: &mut [NewTask]) -> Result<(), String> {
    if add.iter().all(|task| task.skills.is_empty()) {
        return Ok(());
    }
    let Ok(folder) = run_skills::Folder::read(&home.join("skills")) else {
        return Ok(());
    };
    for task in add.iter_mut().filter(|task| !task.skills.is_empty()) {
        let gathered = folder.gather(&task.skills, |_, text| skills::role_may_start(text, role));
        if let Ok(given) = gathered {
            task.needs = run_skills::join(&task.needs.own, task.tool.as_deref(), &given)
                .map_err(|refusal| format!("the needs of '{}': {refusal}", task.title))?;
        }
    }
    Ok(())
}

/// A subagent reads the brief and no skill files, and the core runs it on no machine. Naming skills or needs on one
/// would make a run that never loads or meets them.
fn subagent_extras(add: &[NewTask]) -> Option<String> {
    add.iter()
        .filter(|task| task.tool.as_deref() == Some("subagent"))
        .find_map(|task| {
            if !task.skills.is_empty() {
                Some(format!(
                    "the task '{}' is a subagent and does not load skills",
                    task.title
                ))
            } else if !task.needs.own.is_empty() {
                Some(format!(
                    "the task '{}' is a subagent, which the core runs, and takes no needs",
                    task.title
                ))
            } else {
                None
            }
        })
}

/// Why the arguments change nothing the table takes, if they do not.
fn refused(arguments: &Arguments) -> Option<&'static str> {
    if arguments.add.is_empty()
        && arguments.drop.is_empty()
        && arguments.decided.is_empty()
        && arguments.line.is_none()
    {
        return Some("plan needs at least one of add, drop, decided or line");
    }
    if arguments
        .decided
        .iter()
        .any(|decided| decided.said.trim().is_empty() || !(1..=3).contains(&decided.tier))
    {
        return Some("every decided entry needs said and a tier of 1, 2 or 3");
    }
    if arguments.decided.iter().any(|decided| {
        decided.by == By::Agent
            && decided.tier == 3
            && decided
                .why
                .as_deref()
                .is_none_or(|why| why.trim().is_empty())
    }) {
        return Some(
            "a tier-3 decided entry needs why: what the decision rests on and what changes if it is wrong, in one or two sentences",
        );
    }
    arguments
        .drop
        .iter()
        .any(|removal| removal.why.trim().is_empty())
        .then_some("every dropped task needs a why")
}
