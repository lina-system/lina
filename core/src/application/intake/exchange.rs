use super::{
    AgentId, IntakeConfig, IntakeDecision, IntakeError, IntakeRequest, PassDelivery,
    PreparedIntake, Source, Store, StoreError, Transaction, Uuid, commit_prepared, prepare_inner,
    store,
};
use crate::talk::consult::{self, ConsultBlock, ConsultOp};

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) struct Exchange {
    pub from: Uuid,
    pub answer_to: Option<Uuid>,
}

/// File an agent message by rule. A reply names the decision for the original question.
pub async fn send_from(
    store: &Store,
    request: &IntakeRequest,
    config: &IntakeConfig,
    from: Uuid,
) -> Result<IntakeDecision, IntakeError> {
    send_from_inner(store, request, config, from, None).await
}

/// File a consultation message (open, revise, follow-up, or final answer) inside the same
/// commit transaction as its intake decision and `#30` delivery receipt.
pub(crate) async fn send_from_consultation(
    store: &Store,
    request: &IntakeRequest,
    config: &IntakeConfig,
    from: Uuid,
    op: ConsultOp,
) -> Result<IntakeDecision, IntakeError> {
    send_from_inner(store, request, config, from, Some(op)).await
}

async fn send_from_inner(
    store: &Store,
    request: &IntakeRequest,
    config: &IntakeConfig,
    from: Uuid,
    consult_op: Option<ConsultOp>,
) -> Result<IntakeDecision, IntakeError> {
    if request.source != Source::Agent || request.sender.trim() == request.agent.trim() {
        return Err(IntakeError::Invalid("expected two distinct agents".into()));
    }
    let sender = AgentId::new(request.sender.trim());
    let owns = store
        .scoped(&sender, async |tx| {
            crate::talk::queries::owns_conversation(tx, from, sender.as_str()).await
        })
        .await?;
    if !owns {
        return Err(IntakeError::Invalid("unknown sending conversation".into()));
    }
    let delivery = PassDelivery::From(Exchange {
        from,
        answer_to: request.reply_to,
    });
    let prepared = prepare_inner(
        store, request, config, None, delivery, None, false, consult_op,
    )
    .await?;
    let mut decision = match prepared {
        PreparedIntake::Done(d) => *d,
        PreparedIntake::PendingCommit(p) => commit_prepared(store, None, *p).await?.decision,
    };
    // A competing reply can carry different text from the one in the conversation.
    if decision.deduplicated {
        decision.session_payload = None;
    }
    Ok(decision)
}

pub(super) enum Destination {
    Original(Uuid),
    Answered(Box<store::StoredDecision>),
    Obsolete(ConsultBlock),
    Unknown,
}

async fn conversation_status(
    tx: &Transaction<'_>,
    conversation: Uuid,
    agent: &str,
) -> Result<Result<(), ConsultBlock>, StoreError> {
    match crate::talk::queries::conversation_kind(tx, conversation, agent)
        .await?
        .as_deref()
    {
        Some("app") => Ok(Ok(())),
        Some("goal") => {
            let row = tx
                .query_opt(
                    "SELECT agent, state FROM goals.goals WHERE conversation_id = $1",
                    &[&conversation],
                )
                .await?;
            let Some(row) = row else {
                // An accepted transfer creates a fresh conversation for the new owner.
                return Ok(Err(ConsultBlock::Transferred));
            };
            let goal_agent: String = row.get(0);
            let goal_state: String = row.get(1);
            if goal_agent != agent {
                return Ok(Err(ConsultBlock::Transferred));
            }
            if goal_state != "open" {
                return Ok(Err(ConsultBlock::ClosedGoal));
            }
            Ok(Ok(()))
        }
        _ => Ok(Err(ConsultBlock::Unknown)),
    }
}

pub(super) async fn check_reply_destination(
    tx: &Transaction<'_>,
    question: Uuid,
    thread_key: Option<&str>,
    origin: Option<Uuid>,
    agent: &AgentId,
) -> Result<Destination, StoreError> {
    if let Some(result) = consult::check_reply_target_if_any(tx, question, thread_key).await? {
        return match result {
            Ok(conv) => match conversation_status(tx, conv, agent.as_str()).await? {
                Ok(()) => Ok(Destination::Original(conv)),
                Err(block) => Ok(Destination::Obsolete(block)),
            },
            Err(ConsultBlock::AlreadyAnswered) => match store::find_answer(tx, question).await? {
                Some(mut answer) => {
                    answer.decision.deduplicated = true;
                    Ok(Destination::Answered(Box::new(answer)))
                }
                None => Ok(Destination::Obsolete(ConsultBlock::AlreadyAnswered)),
            },
            Err(block) => Ok(Destination::Obsolete(block)),
        };
    }
    if let Some(conv) = origin {
        if let Err(block) = conversation_status(tx, conv, agent.as_str()).await? {
            return Ok(match block {
                ConsultBlock::Unknown => Destination::Unknown,
                other => Destination::Obsolete(other),
            });
        }
        if let Some(mut answer) = store::find_answer(tx, question).await? {
            answer.decision.deduplicated = true;
            return Ok(Destination::Answered(Box::new(answer)));
        }
        return Ok(Destination::Original(conv));
    }
    if let Some(mut answer) = store::find_answer(tx, question).await? {
        answer.decision.deduplicated = true;
        return Ok(Destination::Answered(Box::new(answer)));
    }
    Ok(Destination::Unknown)
}

pub(super) async fn destination(
    tx: &Transaction<'_>,
    question: Uuid,
    agent: &AgentId,
    sender: &str,
) -> Result<Destination, StoreError> {
    // Different request keys compete for one answer. Read the winner only after locking the target message.
    // Allows replying to a passed question, an attach_goal delivered to an owned goal session, or a prior
    // agent message in a multi-turn thread (subject to the 3-round-trip limit).
    let question_row = tx
        .query_opt(
            "SELECT d.source_conversation, d.thread_key FROM public.intake_decisions d
             WHERE d.decision_id = $1 AND d.source = 'agent' AND d.agent = $2 AND d.sender = $3
               AND d.route IN ('pass', 'attach_goal') AND d.source_conversation IS NOT NULL
             FOR UPDATE OF d",
            &[&question, &sender, &agent.as_str()],
        )
        .await?;
    let Some(row) = question_row else {
        return Ok(Destination::Unknown);
    };
    let source_conversation: Uuid = row.get(0);
    let thread_key: Option<String> = row.get(1);
    check_reply_destination(
        tx,
        question,
        thread_key.as_deref(),
        Some(source_conversation),
        agent,
    )
    .await
}
