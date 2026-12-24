//! ask: answers a question from readable memory via the same retrieval legs as `search` (`memory::ask`).

use std::collections::HashMap;

use futures_util::future::BoxFuture;
use serde_json::Value;
use uuid::Uuid;

use super::{Needs, Step, Tools, arg_str, search};
use crate::goals;
use crate::memory::ask as memory_ask;
use crate::model::SearchSource;
use crate::store::{StoreError, Transaction};

struct GoalsWork;

impl memory_ask::WorkVersions for GoalsWork {
    fn snapshots<'a>(
        &'a self,
        tx: &'a Transaction<'_>,
        refs: &'a [String],
    ) -> BoxFuture<'a, Result<HashMap<String, memory_ask::WorkSnapshot>, StoreError>> {
        Box::pin(async move {
            let mut goal_ids = Vec::new();
            let mut todo_ids = Vec::new();
            let mut decision_ids = Vec::new();
            for reference in refs {
                if let Some(id) = reference
                    .strip_prefix("goal:")
                    .and_then(|s| Uuid::parse_str(s).ok())
                {
                    goal_ids.push(id);
                } else if let Some(id) = reference
                    .strip_prefix("todo:")
                    .and_then(|s| Uuid::parse_str(s).ok())
                {
                    todo_ids.push(id);
                } else if let Some(id) = reference
                    .strip_prefix("decision:")
                    .and_then(|s| s.parse::<i64>().ok())
                {
                    decision_ids.push(id);
                }
            }
            Ok(
                goals::work_snapshots(tx, &goal_ids, &todo_ids, &decision_ids)
                    .await?
                    .into_iter()
                    .map(|(k, v)| {
                        (
                            k,
                            memory_ask::WorkSnapshot {
                                revision: v.revision,
                                date: v.date,
                                grade: v.grade,
                                text: v.text,
                            },
                        )
                    })
                    .collect(),
            )
        })
    }
}

pub fn register(tools: &mut Tools, needs: &Needs) {
    let ctx = (
        needs.turn.agent.clone(),
        needs.conversation,
        needs.turn.id,
        needs.services.store.clone(),
        needs.services.embed.clone(),
        needs.services.model.clone(),
    );
    tools.add(
        "ask",
        "Ask memory a question in words and get one synthesized answer with citations to the readable rows it rests on, plus an unknown note when the evidence does not settle the question. It uses the same term and vector retrieval, agent scope, and person isolation as search, marks external-grade rows as quoted, keeps trust grades and both sides of contested lines (naming the trusted one), never answers from outside model knowledge, and never writes its answer back as a fact. evidence lists every ref the answer was built from, cited or not. Pass any cited ref to open for its full text. Costs one model request when not served from cache.",
        obj!({
            "question": {"type": "string", "description": "The question to answer strictly from readable memory."},
            "about": {"type": "string", "description": "Optional subject focus: person, us, page:<slug>, agent:<id>, or a name/topic."}
        }, "question"),
        Step::Memory,
        None,
        |args| arg_str(args, "question").to_owned(),
        ctx,
        |(agent, conversation, turn, store, embed, model), args, _| async move {
            let question = arg_str(&args, "question").trim();
            ensure!(!question.is_empty(), "ask requires a non-empty question.");
            ensure!(
                question.chars().count() <= memory_ask::MAX_QUESTION_CHARS,
                format!("question is longer than {} characters.", memory_ask::MAX_QUESTION_CHARS)
            );
            let about = args
                .get("about")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty());
            if let Some(subject) = about {
                ensure!(
                    subject.chars().count() <= memory_ask::MAX_ABOUT_CHARS,
                    format!("about is longer than {} characters.", memory_ask::MAX_ABOUT_CHARS)
                );
            }
            let term_strings = memory_ask::search_terms(question, about);
            let term_refs: Vec<&str> = term_strings.iter().map(String::as_str).collect();
            let embed_query = match about {
                Some(subject) if !matches!(subject.to_ascii_lowercase().as_str(), "person" | "owner" | "us") => {
                    format!("{question} {subject}")
                }
                _ => question.to_owned(),
            };
            let (candidates, missing, can_cache) = search::retrieve_raw(
                &store,
                &embed,
                &agent,
                SearchSource::Turn(turn),
                &term_refs,
                &embed_query,
            )
            .await?;
            memory_ask::answer(
                &store,
                &model,
                &agent,
                conversation,
                turn,
                question,
                about,
                candidates,
                missing,
                can_cache,
                Some(&GoalsWork),
            )
            .await
        },
    );
}
