//! Standing instructions and corrections come only from the person's text on this turn.
use super::{Ctx, Needs, Step, ToolErr, Tools, arg_str, err, parse_args};
use crate::memory::corrections;
use crate::memory::learn::findings;
use crate::memory::terms::{self, TermEntry, TermInput, TermStatus};
use crate::store::Transaction;
use crate::talk::records;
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
    text: Option<String>,
    filter: Option<Value>,
    term: Option<TermInput>,
    card: Option<Uuid>,
    #[serde(default)]
    reason: String,
}

pub fn register(tools: &mut Tools, needs: &Needs) {
    let mut description = "When the person says always, never or from now on about how to work, add their exact words now and acknowledge in one line. Use all only when they name everyone. When they correct how you just worked, call correct now, even for a one-off correction. When they correct a word or term for a subject, call correct with term so it stays scoped to this person and subject, never to voice or other subjects. List to find the id to change or end a rule, a term correction, or the card a person declined. Never ask why they declined. If they volunteer why, explain records their reason. Only add a rule if they ask.".to_owned();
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
            "text":{"type":"string","description":"Quote the new rule from this message."},
            "scope":{"type":"string","enum":["agent","all"],"description":"Defaults to this agent."},
            "id":{"type":"string","description":"Rule or term correction id to change or end"},
            "card":{"type":"string","description":"Declined card correction id to explain or derive a rule from"},
            "reason":{"type":"string","description":"Quote their reason if given."},
            "term":{"type":"object","description":"For action correct when the person corrects a term for a subject; keeps terminology scoped to this person and subject.",
                "properties":{"avoid":{"type":"string"},"use":{"type":"string"},"subject":{"type":"string"}},"required":["use","subject"],"additionalProperties":false},
            "filter":{"type":"object","description":"For intake, give an item type and the source, person or room it applies to.",
                "properties":{"item":{"type":"string"},"source":{"type":"string"},"person":{"type":"string"},"room":{"type":"string"}},"required":["item"],"additionalProperties":false}
        },"action"),
        Step::Memory, Some(4000), |args| arg_str(args,"action").to_owned(), Ctx::new(needs),
        |ctx,args,_| async move {
            let args = parse_args::<Args>("rule",args)?;
            Ok(ctx.tx(async |tx| apply(tx,&ctx,args).await).await)
        },
    );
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
    if matches!(args.action, Action::List) {
        let mut out: Value = tx.query_one("SELECT jsonb_build_object('rules', ARRAY(
            SELECT jsonb_build_object('id',rule_id,'scope',scope,'text',statement,'filter',filter_match)
            FROM memory.standing_rules WHERE status='active' ORDER BY said_at DESC,rule_id),
            'cards', ARRAY(SELECT detail || jsonb_build_object('card',correction_id) FROM memory.corrections
            WHERE about='card' ORDER BY decision_id DESC LIMIT 5))",&[]).await?.get(0);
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
        if ctx.learned_findings {
            let active_findings: Vec<Value> = findings::list_active_summaries(tx)
                .await?
                .into_iter()
                .map(|f| {
                    json!({
                        "id": f.finding_id,
                        "version": f.version,
                        "key": f.finding_key,
                        "summary": f.summary,
                    })
                })
                .collect();
            out["findings"] = Value::Array(active_findings);
        }
        return Ok(out);
    }
    if matches!(args.action, Action::Correct) {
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
        tx.execute("INSERT INTO memory.corrections(correction_id,agent_id,conversation_id,message_uid,said,about,reason)
            VALUES(gen_random_uuid(),public.lina_current_agent(),$1,$2,$3,'work',$4)
            ON CONFLICT (agent_id,message_uid) WHERE about='work' DO NOTHING",&[&ctx.conv,&uid,&words,&args.reason]).await?;
        return Ok(json!({"corrected":true}));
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
    ensure!(
        !text.trim().is_empty() && words.contains(text),
        "Quote the person's own words from this turn."
    );
    let mut scope = args.scope.take();
    let mut filter = args.filter.take();
    let id = if matches!(args.action, Action::Add) {
        // The source row serializes repeated calls, including two calls in one model response.
        if let Some(row) = tx.query_opt(
            "SELECT rule_id, version, scope FROM memory.standing_rules
             WHERE source_uid=$1 AND statement=$2 AND status='active' AND filter_match IS NOT DISTINCT FROM $3 LIMIT 1",
            &[&uid,&text,&filter],
        ).await? {
            return Ok(json!({"id":row.get::<_,Uuid>(0),"version":row.get::<_,i32>(1),"scope":row.get::<_,&str>(2),"status":"active"}));
        }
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
                "SELECT scope,filter_match FROM memory.standing_rules
             WHERE rule_id=$1 AND status='active' AND scope IN ('agent','all')",
                &[&id],
            )
            .await?;
        let Some(prior) = prior else {
            if ending && corrections::end_term(tx, id, &person, &uid).await? {
                return Ok(json!({"id":id,"status":"ended","scope":"person+subject"}));
            }
            if ending && findings::retire(tx, id, &uid).await? {
                return Ok(json!({"id":id,"status":"retired","scope":"finding"}));
            }
            return Ok(err("No such active rule."));
        };
        if ending || scope.is_none() {
            scope = Some(prior.get(0));
        }
        if ending || filter.is_none() {
            filter = prior.get(1);
        }
        id
    };
    if !ending && let Some(f) = &filter {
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
    if !ending && args.card.is_some() && !args.reason.is_empty() {
        explain(tx, &args, &uid).await?;
    }
    let scope = scope.unwrap_or_else(|| "agent".into());
    let target = if scope == "all" {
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
            "SELECT memory.record_standing_rule($1,$2,$3,$4,$5,NULL,$6,$7,'{}',$8)",
            &[&id, &uid, &kind, &scope, &target, &text, &status, &filter],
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
    Ok(json!({"id":id,"version":version,"status":status,"scope":scope}))
}
