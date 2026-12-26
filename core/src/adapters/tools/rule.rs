//! Standing instructions and corrections come only from the person's text on this turn.
use super::{Ctx, Needs, Step, ToolErr, Tools, arg_str, err, parse_args};
use crate::goals::{GoalId, session};
use crate::memory::bonds::DisplayReveal;
use crate::memory::corrections::{self, Reach, ReachKind};
use crate::memory::exclusion;
use crate::memory::habits;
use crate::memory::learn::findings;
use crate::memory::terms::{self, TermEntry, TermInput, TermStatus};
use crate::store::Transaction;
use crate::talk::records;
use crate::world::character;
use serde::Deserialize;
use serde_json::{Value, json};
use uuid::Uuid;

#[derive(Deserialize)]
#[serde(rename_all = "lowercase")]
enum Action {
    List,
    Add,
    Change,
    End,
    Correct,
    Explain,
}

#[derive(Deserialize)]
struct Args {
    action: Action,
    id: Option<Uuid>,
    scope: Option<String>,
    goal: Option<Uuid>,
    text: Option<String>,
    filter: Option<Value>,
    term: Option<TermInput>,
    card: Option<Uuid>,
    #[serde(default)]
    reason: String,
    about: Option<String>,
    context_goal: Option<String>,
    context_time: Option<String>,
    context_state: Option<String>,
    feelings: Option<DisplayReveal>,
    next: Option<String>,
    recipient: Option<String>,
    reach: Option<ReachKind>,
    same_as: Option<Uuid>,
}

/// The engine cuts the middle out of a result above 24 KiB. A forget finds a listed rule by its id and a habit by the ids
/// of its corrections, so no list may reach that, also with the note a repeated call gets.
const LIST_PAGE_BYTES: usize = 20_000;

pub fn register(tools: &mut Tools, needs: &Needs) {
    let mut description = "When the person says always, never or from now on about how to work, add their exact words now and acknowledge in one line. Use goal when the rule holds only for one goal. Use all only when they name everyone. When they correct how you just worked, call correct now, even for a one-off correction, name the recipient when the work was for one, and say with reach whether it is about how the person works or depends on that recipient. If the result lists an earlier correction that asked for the same change in the same kind of work, call correct again with same_as; when unsure, do not. When they correct how you talked (such as length or tone), call correct with about set to style and their exact whole sentence(s). When they correct a word or term for a subject, call correct with term so it stays scoped to this person and subject, never to voice or other subjects. When they object to a habit, end it at once with its id, and end every other habit the objection covers. List to find the id to change or end a rule, a habit, a style line to forget, a term correction, or the card a person declined. Never ask why they declined. If they volunteer why, explain records their reason. Only add a rule if they ask.".to_owned();
    if needs.services.learned_findings {
        description.push_str(
            " When the person asks to stop using a learned finding or way of working, call end with that finding id so it is retired and neither listed nor proposed again.",
        );
    }
    tools.add(
        "rule",
        description,
        obj!({
            "action":{"type":"string","enum":["add","list","change","end","correct","explain"]},
            "text":{"type":"string","description":"Quote the new rule or style correction verbatim as whole sentence(s) from this message."},
            "scope":{"type":"string","enum":["agent","all","goal"],"description":"Defaults to this agent. Use goal when the rule holds only for one goal."},
            "goal":{"type":"string","description":"Goal id when scope is goal outside that goal's conversation."},
            "id":{"type":"string","description":"Rule, habit or term correction id to change or end"},
            "next":{"type":"string","description":"For list: the next of the answer before, to read on. Repeat goal if you gave it."},
            "card":{"type":"string","description":"Declined card correction id to explain or derive a rule from"},
            "reason":{"type":"string","description":"Quote their reason if given."},
            "recipient":{"type":"string","description":"For a work correction: the one person or group the corrected work was for. Leave out when there was none or you are unsure."},
            "reach":{"type":"string","enum":["general","recipient","unknown"],"description":"For a work correction: general when it is about how the person works, whoever the work is for, such as titles, file names or the order of a report. recipient when it depends on who the work is for, such as tone or meeting times. unknown (default) when you cannot tell."},
            "same_as":{"type":"string","description":"For a work correction: id of the earlier correction, from the result's earlier list, that asked for the same change in the same kind of work."},
            "about":{"type":"string","enum":["work","style"],"description":"For correct: work (default) or style for how you talked."},
            "context_goal":{"type":"string","enum":["any","goal_running","no_goal"],"description":"For style corrections: when it holds relative to running goals."},
            "context_time":{"type":"string","enum":["any","morning","afternoon","evening","night"],"description":"For style corrections: time of day when it holds."},
            "context_state":{"type":"string","enum":["any","after_hard_day"],"description":"For style corrections: state when it holds."},
            "feelings":{"type":"string","enum":["low","some","high"],"description":"For add or change with scope agent, only when the rule is about how openly you show your own feelings: how much of a feeling you show from now on. Give it again when you change such a rule."},
            "term":{"type":"object","description":"For action correct when the person corrects a term for a subject; keeps terminology scoped to this person and subject.",
                "properties":{"avoid":{"type":"string"},"use":{"type":"string"},"subject":{"type":"string"}},"required":["use","subject"],"additionalProperties":false},
            "filter":{"type":"object","description":"For intake, give an item type and the source, person or room it applies to.",
                "properties":{"item":{"type":"string"},"source":{"type":"string"},"person":{"type":"string"},"room":{"type":"string"}},"required":["item"],"additionalProperties":false}
        },"action"),
        Step::Memory, None, |args| arg_str(args,"action").to_owned(), Ctx::new(needs),
        |ctx,args,_| async move {
            let args = parse_args::<Args>("rule",args)?;
            Ok(ctx.tx(async |tx| apply(tx,&ctx,args).await).await)
        },
    );
}

/// The whole items after the one named `after` that fit a page, at least one. `next` names the last item when more follow.
fn list_page(mut all: Value, after: Option<&str>) -> Result<Value, ToolErr> {
    let mut items = Vec::new();
    for kind in ["rules", "cards", "styles", "terms", "habits", "findings"] {
        if let Some(listed) = all.get_mut(kind).and_then(Value::as_array_mut) {
            items.extend(listed.drain(..).map(|item| (kind, item)));
        }
    }
    let name = |kind: &str, item: &Value| {
        item[if kind == "cards" { "card" } else { "id" }]
            .as_str()
            .map(str::to_owned)
    };
    let start = match after {
        None => 0,
        Some(after) => {
            1 + items
                .iter()
                .position(|(kind, item)| name(kind, item).as_deref() == Some(after))
                .ok_or_else(|| err("The list has changed since. List again without next."))?
        }
    };
    let mut bytes = 0;
    let mut last = None;
    for (kind, item) in items.into_iter().skip(start) {
        bytes += item.to_string().len() + 1;
        if last.is_some() && bytes > LIST_PAGE_BYTES {
            all["next"] = json!(last);
            break;
        }
        last = name(kind, &item);
        if let Some(page) = all[kind].as_array_mut() {
            page.push(item);
        }
    }
    Ok(all)
}

async fn explain(tx: &Transaction<'_>, args: &Args, uid: &str) -> Result<(), ToolErr> {
    ensure!(
        !args.reason.trim().is_empty(),
        "Give the reason they stated."
    );
    let changed = tx
        .execute(
            "UPDATE memory.corrections SET reason=$2, reason_uid=$3
             WHERE correction_id=$1 AND about='card'",
            &[&args.card, &args.reason, &uid],
        )
        .await?;
    ensure!(changed == 1, "List the declined cards first.");
    Ok(())
}

async fn apply(tx: &Transaction<'_>, ctx: &Ctx, mut args: Args) -> Result<Value, ToolErr> {
    if matches!(args.action, Action::Correct | Action::End) {
        habits::lock(tx).await?;
    }
    let missing = || err("This turn has no message from the person.");
    let (uid, raw_words, person) = crate::talk::queries::rule_source_message(tx, ctx.turn)
        .await?
        .ok_or_else(missing)?;
    let words = raw_words
        .as_deref()
        .filter(|s| !s.trim().is_empty())
        .ok_or_else(missing)?;
    ensure!(
        words.contains(&args.reason),
        "Quote the person's reason exactly."
    );
    let conv_goal = session::of_conversation(tx, ctx.conv).await?;
    let resolve_goal = async |requested: Option<Uuid>| -> Result<Uuid, ToolErr> {
        let gid = match (&conv_goal, requested) {
            (Some(g), None) => g.id.0,
            (Some(g), Some(r)) if r == g.id.0 => r,
            (Some(_), Some(_)) => {
                return Err(ToolErr::Refusal(err(
                    "This conversation belongs to another goal.",
                )));
            }
            (None, Some(r)) => r,
            (None, None) => {
                return Err(ToolErr::Refusal(err("Give the goal id for a goal rule.")));
            }
        };
        // Hold FOR SHARE on the goal row through validation and rule insertion so closure waits.
        let goal = session::of_goal_for_share(tx, GoalId(gid))
            .await?
            .filter(|g| g.agent == ctx.agent)
            .ok_or_else(|| ToolErr::Refusal(err("No such goal.")))?;
        ensure!(goal.state == "open", "This goal is not open.");
        Ok(goal.id.0)
    };
    let scoped_place = match (&conv_goal, args.goal) {
        (Some(g), None) => Some(crate::memory::briefing::goal_place(g.id.0)),
        (Some(g), Some(r)) if r == g.id.0 => Some(crate::memory::briefing::goal_place(r)),
        (Some(_), Some(_)) => {
            return Err(ToolErr::Refusal(err(
                "This conversation belongs to another goal.",
            )));
        }
        (None, Some(r)) => Some(crate::memory::briefing::goal_place(r)),
        (None, None) => None,
    };
    if matches!(args.action, Action::List) {
        let mut out: Value = tx
            .query_one(
                "SELECT jsonb_build_object('rules', ARRAY(
            SELECT jsonb_build_object('id',rule_id,'scope',CASE WHEN scope='place' AND place_ref LIKE 'goal:%' THEN 'goal' ELSE scope END,'text',statement,'filter',filter_match,'place',place_ref)
            FROM memory.standing_rules
            WHERE status='active' AND (scope IN ('all','agent') OR (scope='place' AND (place_ref NOT LIKE 'goal:%' OR place_ref=$1)))
            ORDER BY said_at DESC,rule_id),
            'cards', ARRAY(SELECT detail || jsonb_build_object('card',correction_id) FROM memory.corrections
            WHERE about='card' ORDER BY decision_id DESC LIMIT 5))",
                &[&scoped_place],
            )
            .await?
            .get(0);
        let styles: Vec<Value> = crate::memory::style::list_for_agent(tx, "owner")
            .await?
            .into_iter()
            .map(|line| {
                json!({
                    "id": format!("style:{}", line.style_id),
                    "kind": line.kind,
                    "status": line.status,
                    "statement": line.statement,
                    "behavior_code": line.behavior_code,
                    "context": line.context,
                })
            })
            .collect();
        out["styles"] = json!(styles);
        let rows = corrections::list_term_rows(tx).await?;
        let uids: Vec<String> = rows.iter().map(|e| e.source_uid.clone()).collect();
        let live = records::live_owner_speakers(tx, &uids).await?;
        let own_terms: Vec<Value> = rows
            .into_iter()
            .filter(|e| {
                e.status == TermStatus::Active
                    && e.person == person
                    && live.get(&e.source_uid).is_some_and(|s| s == &e.person)
            })
            .map(|e| {
                json!({
                    "id": e.id,
                    "subject": e.subject,
                    "avoid": e.avoid,
                    "use": e.use_term,
                    "scope": "person+subject"
                })
            })
            .collect();
        out["terms"] = Value::Array(own_terms);
        out["habits"] = Value::Array(habits::list(tx).await?);
        if ctx.learned_findings {
            let active_findings: Vec<Value> = findings::list_active_summaries(tx)
                .await?
                .into_iter()
                .map(|f| {
                    json!({
                        "id": f.finding_id,
                        "version": f.version,
                        "key": f.finding_key,
                    })
                })
                .collect();
            out["findings"] = Value::Array(active_findings);
        }
        return list_page(out, args.next.as_deref().filter(|next| !next.is_empty()));
    }
    if matches!(args.action, Action::Correct) {
        if args.about.as_deref() == Some("style") {
            let text = args.text.as_deref().unwrap_or(words);
            let statement =
                crate::memory::style::validate_said_statement(words, text).map_err(err)?;
            let context = crate::memory::style::StyleContext {
                goal: crate::memory::style::GoalContext::parse(
                    args.context_goal.as_deref().unwrap_or("any"),
                )
                .map_err(err)?,
                time: crate::memory::style::TimeContext::parse(
                    args.context_time.as_deref().unwrap_or("any"),
                )
                .map_err(err)?,
                state: crate::memory::style::StateContext::parse(
                    args.context_state.as_deref().unwrap_or("any"),
                )
                .map_err(err)?,
            };
            let detail = json!({
                "statement": statement,
                "context": context,
            });
            let correction_id = crate::memory::corrections::add_style(
                tx,
                ctx.conv,
                &uid,
                words,
                &detail,
                &args.reason,
            )
            .await?;
            let recorded = crate::memory::style::record_said_evidence(
                tx,
                "owner",
                ctx.conv,
                &uid,
                &statement,
                context,
                Some(correction_id),
                1,
                None,
                None,
            )
            .await?;
            return Ok(json!({
                "corrected": true,
                "about": "style",
                "style_id": recorded.style_id,
                "status": recorded.status,
            }));
        }
        if let Some(term_input) = args.term.take() {
            let valid = match terms::validate_owner_correction(words, &term_input) {
                Ok(v) => v,
                Err(msg) => return Ok(err(msg)),
            };
            let entry = TermEntry {
                id: Uuid::new_v4(),
                avoid: valid.avoid.clone(),
                use_term: valid.use_term.clone(),
                subject: valid.subject.clone(),
                person: person.clone(),
                status: TermStatus::Active,
                source_uid: uid.clone(),
                ended_at: None,
                ended_by_uid: None,
            };
            let id = corrections::add_term(tx, ctx.conv, &uid, words, &args.reason, &entry).await?;
            return Ok(json!({
                "corrected": true,
                "term_id": id,
                "subject": valid.subject,
                "avoid": valid.avoid,
                "use": valid.use_term,
                "scope": "person+subject"
            }));
        }
        let told = Reach {
            kind: args.reach,
            recipient: habits::recipient(args.recipient.as_deref()).map_err(err)?,
            goal: conv_goal.as_ref().map(|g| g.id.0),
        };
        let (id, reach_kept) =
            corrections::add_work(tx, ctx.conv, &uid, words, &args.reason, &told).await?;
        let mut out = json!({"corrected":true,"id":id});
        if reach_kept {
            out["reach_kept"] = json!(
                "This correction already counts toward a habit, so the reach or the recipient you gave now was not taken."
            );
        }
        match args.same_as {
            None => out["earlier"] = Value::Array(habits::earlier(tx, id).await?),
            // The correction stays recorded when it makes no habit.
            Some(earlier) => match habits::keep(tx, id, earlier).await? {
                Ok(kept) => {
                    out["habit"] = json!(kept.habit);
                    if kept.recipient_missing {
                        out["recipient_missing"] = json!(
                            "The habit depends on the recipient and no correction names one, so no prompt shows it yet. When you know whom this work was for, call correct again with recipient."
                        );
                    }
                }
                Err(why) => out["no_habit"] = json!(why),
            },
        }
        return Ok(out);
    }
    if args.term.is_some() {
        return Ok(err(
            "Use action 'correct' with term so terminology stays scoped to this person and subject.",
        ));
    }
    if matches!(args.action, Action::Explain) {
        explain(tx, &args, &uid).await?;
        return Ok(json!({"explained":args.card}));
    }
    let ending = matches!(args.action, Action::End);
    let text = if ending {
        words
    } else {
        args.text.as_deref().unwrap_or(words)
    };
    if !ending && let Err(why) = crate::memory::own_words::check_sentences(words, text) {
        return Err(ToolErr::Refusal(err(why)));
    }
    ensure!(
        ending || !exclusion::is_all_excluded(tx, text).await?,
        exclusion::REFUSED
    );
    let mut scope = args.scope.take();
    let mut filter = args.filter.take();
    let mut place_ref: Option<String> = None;
    let id = if matches!(args.action, Action::Add) {
        let req_scope = scope.as_deref().unwrap_or("agent");
        let (db_scope, db_place) = if req_scope == "goal" {
            ensure!(
                filter.is_none(),
                "Intake filters cannot be scoped to a goal."
            );
            (
                "place",
                Some(crate::memory::briefing::goal_place(
                    resolve_goal(args.goal).await?,
                )),
            )
        } else {
            (req_scope, None)
        };
        // The source row serializes repeated calls, including two calls in one model response.
        if let Some(row) = tx.query_opt(
            "SELECT rule_id, version, scope, place_ref FROM memory.standing_rules
             WHERE source_uid=$1 AND statement=$2 AND status='active' AND filter_match IS NOT DISTINCT FROM $3
               AND scope=$4 AND place_ref IS NOT DISTINCT FROM $5 LIMIT 1",
            &[&uid,&text,&filter,&db_scope,&db_place],
        ).await? {
            let stored_scope: &str = row.get(2);
            let stored_place: Option<String> = row.get(3);
            let reply_scope = if stored_scope == "place" { "goal" } else { stored_scope };
            let mut out = json!({"id":row.get::<_,Uuid>(0),"version":row.get::<_,i32>(1),"scope":reply_scope,"status":"active"});
            if let Some(goal_id) = stored_place.as_deref().and_then(|p| p.strip_prefix("goal:")) {
                out["goal"] = json!(goal_id);
            }
            return Ok(out);
        }
        place_ref = db_place;
        Uuid::new_v4()
    } else {
        let id = args.id.ok_or_else(|| err("List the rules for the id."))?;
        tx.query_one(
            "SELECT pg_advisory_xact_lock(hashtextextended($1::uuid::text,0))",
            &[&id],
        )
        .await?;
        let prior = tx
            .query_opt(
                "SELECT scope,filter_match,place_ref FROM memory.standing_rules
             WHERE rule_id=$1 AND status='active'
               AND (scope IN ('agent','all') OR (scope='place' AND place_ref=$2))",
                &[&id, &scoped_place],
            )
            .await?;
        let Some(prior) = prior else {
            if ending && corrections::end_term(tx, id, &person, &uid).await? {
                return Ok(json!({"id":id,"status":"ended","scope":"person+subject"}));
            }
            if ending && habits::end(tx, id, &uid).await? {
                return Ok(json!({"id":id,"status":"ended","scope":"habit"}));
            }
            if ending && findings::retire(tx, id, &uid).await? {
                return Ok(json!({"id":id,"status":"retired","scope":"finding"}));
            }
            return Ok(err("No such active rule."));
        };
        let prior_scope: String = prior.get(0);
        let prior_place: Option<String> = prior.get(2);
        if ending || scope.is_none() {
            scope = Some(if prior_scope == "place" {
                "goal".into()
            } else {
                prior_scope
            });
            place_ref = prior_place;
            if !ending
                && let Some(existing) = place_ref.as_deref().and_then(|p| p.strip_prefix("goal:"))
                && let Ok(parsed) = existing.parse::<Uuid>()
            {
                resolve_goal(Some(parsed)).await?;
            }
        } else if scope.as_deref() == Some("goal") {
            let gid = if args.goal.is_none()
                && let Some(existing) = prior_place.as_deref().and_then(|p| p.strip_prefix("goal:"))
                && let Ok(parsed) = existing.parse::<Uuid>()
            {
                resolve_goal(Some(parsed)).await?
            } else {
                resolve_goal(args.goal).await?
            };
            place_ref = Some(crate::memory::briefing::goal_place(gid));
        }
        if ending || filter.is_none() {
            filter = prior.get(1);
        }
        id
    };
    if !ending && let Some(f) = &filter {
        ensure!(
            scope.as_deref() != Some("goal"),
            "Intake filters cannot be scoped to a goal."
        );
        let present = |key: &str| f[key].as_str().is_some_and(|v| !v.trim().is_empty());
        ensure!(
            present("item") && ["room", "source", "person"].into_iter().any(present),
            "Give the item type and its room, source or person."
        );
    }
    if !ending && filter.is_none() {
        ensure!(
            crate::memory::briefing::rule_fits(text),
            "The rule is too long for the briefing. Quote a shorter instruction."
        );
    }
    ensure!(
        args.feelings.is_none() || (!ending && scope.as_deref().unwrap_or("agent") == "agent"),
        "How openly you show feelings is a rule of yours alone. Use add or change with scope agent."
    );
    if !ending && args.card.is_some() && !args.reason.is_empty() {
        explain(tx, &args, &uid).await?;
    }
    let reply_scope = scope.unwrap_or_else(|| "agent".into());
    let db_scope = if reply_scope == "goal" {
        "place"
    } else {
        reply_scope.as_str()
    };
    let target = if reply_scope == "all" || reply_scope == "goal" {
        "*".to_string()
    } else {
        format!("agent:{}", ctx.agent.as_str())
    };
    let kind = if filter.is_some() {
        "filter"
    } else {
        "conduct"
    };
    let status = if ending { "ended" } else { "active" };
    let version: i32 = tx
        .query_one(
            "SELECT memory.record_standing_rule($1,$2,$3,$4,$5,$6,$7,$8,'{}',$9)",
            &[
                &id, &uid, &kind, &db_scope, &target, &place_ref, &text, &status, &filter,
            ],
        )
        .await?
        .get(0);
    if !ending {
        tx.query_one(
            "SELECT memory.rule_reason($1,$2,$3,$4)",
            &[&id, &version, &args.reason, &args.card],
        )
        .await?;
    }
    if let Some(reveal) = args.feelings {
        character::set_feeling_rule(tx, id, reveal.as_str()).await?;
    }
    let mut out = json!({"id":id,"version":version,"status":status,"scope":reply_scope});
    if let Some(goal_id) = place_ref.as_deref().and_then(|p| p.strip_prefix("goal:")) {
        out["goal"] = json!(goal_id);
    }
    Ok(out)
}
