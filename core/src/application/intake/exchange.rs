use super::{
    AgentId, IntakeConfig, IntakeDecision, IntakeError, IntakeRequest, PassDelivery,
    PreparedIntake, Source, Store, StoreError, Transaction, Uuid, commit_prepared, prepare_inner,
    store,
};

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
    if request.source != Source::Agent || request.sender.trim() == request.agent.trim() {
        return Err(IntakeError::Invalid("expected two distinct agents".into()));
    }
    let sender = AgentId::new(request.sender.trim());
    let owns = store
        .scoped(&sender, async |tx| {
            Ok(tx
                .query_opt(
                    "SELECT 1 FROM talk.conversations
                     WHERE conversation_id = $1 AND agent_id = $2 AND kind IN ('app', 'goal')",
                    &[&from, &sender.as_str()],
                )
                .await?
                .is_some())
        })
        .await?;
    if !owns {
        return Err(IntakeError::Invalid("unknown sending conversation".into()));
    }
    let delivery = PassDelivery::From(Exchange {
        from,
        answer_to: request.reply_to,
    });
    let prepared = prepare_inner(store, request, config, None, delivery, None, false).await?;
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
    Unknown,
}

pub(super) async fn destination(
    tx: &Transaction<'_>,
    question: Uuid,
    agent: &AgentId,
    sender: &str,
) -> Result<Destination, StoreError> {
    // Different request keys compete for one answer. Read the winner only after locking the question.
    let question_row = tx
        .query_opt(
            "SELECT d.source_conversation FROM public.intake_decisions d
             JOIN talk.conversations c ON c.conversation_id = d.source_conversation AND c.agent_id = d.sender
             WHERE d.decision_id = $1 AND d.source = 'agent' AND d.agent = $2 AND d.sender = $3
               AND d.route = 'pass' AND d.answer_to IS NULL
               AND (c.kind = 'app' OR (c.kind = 'goal' AND EXISTS (
                 SELECT 1 FROM goals.goals g WHERE g.conversation_id = c.conversation_id AND g.agent = c.agent_id)))
             FOR UPDATE OF d",
            &[&question, &sender, &agent.as_str()],
        )
        .await?;
    let Some(row) = question_row else {
        return Ok(Destination::Unknown);
    };
    if let Some(mut answer) = store::find_answer(tx, question).await? {
        answer.decision.deduplicated = true;
        return Ok(Destination::Answered(Box::new(answer)));
    }
    Ok(Destination::Original(row.get(0)))
}
