use super::cron::previous_slot;
use crate::memory::{
    routine_outputs::{self, Expectation, Gap, Status},
    sources::{self, Held, Kind, Original},
};
use crate::store::{AgentId, StoreError, Transaction};
use crate::talk::Turn;
use chrono::{DateTime, Utc};
use std::time::SystemTime;
use uuid::Uuid;

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Schedule {
    pub routine: Uuid,
    pub keeper: AgentId,
    pub conversation: Uuid,
    pub revision: i64,
    pub cron: String,
    pub zone: String,
    pub settings_rev: i32,
}

pub(crate) async fn active(
    tx: &Transaction<'_>,
    keeper: &AgentId,
    routine: Uuid,
) -> Result<Option<Schedule>, StoreError> {
    let sql="SELECT r.conversation_id,r.routine_revision,r.cron,r.zone,s.rev FROM public.routines r
       JOIN talk.conversations c ON c.conversation_id=r.conversation_id AND c.agent_id=r.keeper AND c.kind='app'
       CROSS JOIN (SELECT rev,settings FROM public.settings ORDER BY rev DESC LIMIT 1) s
       WHERE r.keeper=$1 AND r.routine_id=$2 AND r.state='on' AND r.job IS NULL
       AND s.settings #> '{channels,mail}'='true'::jsonb AND s.settings #> '{channel_readers,mail}' IS NOT NULL FOR SHARE OF r";
    if crate::talk::agent(tx, keeper).await?.is_none() {
        return Ok(None);
    }
    Ok(tx
        .query_opt(sql, &[&keeper.as_str(), &routine])
        .await?
        .map(|r| Schedule {
            routine,
            keeper: keeper.clone(),
            conversation: r.get(0),
            revision: r.get(1),
            cron: r.get(2),
            zone: r.get(3),
            settings_rev: r.get(4),
        }))
}

pub(crate) async fn release(
    tx: &Transaction<'_>,
    keeper: &AgentId,
    id: Uuid,
    revision: i64,
    account: &str,
    principal: &str,
) -> Result<bool, StoreError> {
    super::lock(tx).await?;
    let query="SELECT d.binding_id,d.released_at IS NOT NULL,r.routine_revision
        FROM public.routines r JOIN memory.routine_bindings b USING(routine_id)
        JOIN public.mail_period_declarations d ON d.binding_id=b.id
        JOIN memory.channel_accounts a ON a.account_id=b.account_id
        WHERE r.routine_id=$1 AND r.keeper=$2 AND b.agent_id=r.keeper AND b.conversation_id=r.conversation_id
        AND b.revision=$3 AND b.holder='owner' AND b.output='mail_count'
        AND a.channel='mail' AND a.key=$4 AND d.principal=sha256(convert_to($5,'UTF8')) FOR UPDATE OF r,d";
    let Some(row) = tx
        .query_opt(
            query,
            &[&id, &keeper.as_str(), &revision, &account, &principal],
        )
        .await?
    else {
        return Ok(false);
    };
    if row.get::<_, bool>(1) {
        let current = row.get::<_, i64>(2);
        let now_bound = "SELECT FROM memory.routine_bindings WHERE routine_id=$1 AND revision=$2 AND output='mail_count'";
        return Ok(
            current == revision + 1 && tx.query_opt(now_bound, &[&id, &current]).await?.is_none()
        );
    }
    if row.get::<_, i64>(2) != revision {
        return Ok(false);
    }
    let binding: i64 = row.get(0);
    tx.execute("UPDATE public.mail_period_declarations SET released_at=clock_timestamp() WHERE binding_id=$1",&[&binding]).await?;
    tx.execute(
        "UPDATE public.routines SET routine_revision=routine_revision+1 WHERE routine_id=$1",
        &[&id],
    )
    .await?;
    tx.execute("UPDATE public.fires SET dispatch='cancelled' WHERE routine_id=$1 AND dispatch='checking' AND routine_revision=$2",&[&id,&revision]).await?;
    super::event(tx, id).await?;
    Ok(true)
}

#[derive(Clone)]
pub(crate) struct Binding {
    pub schedule: Schedule,
    pub account_id: i64,
    pub account: String,
    id: i64,
    first: DateTime<Utc>,
}

impl Schedule {
    pub(crate) async fn bind(
        &self,
        tx: &Transaction<'_>,
        account: String,
        principal: &str,
    ) -> Result<Option<Binding>, StoreError> {
        super::lock(tx).await?;
        if active(tx, &self.keeper, self.routine).await?.as_ref() != Some(self) {
            return Ok(None);
        }
        let sql="INSERT INTO memory.routine_bindings AS b(routine_id,revision,agent_id,conversation_id,cron,zone,account_id,holder,output)
         SELECT r.routine_id,r.routine_revision,r.keeper,r.conversation_id,r.cron,r.zone,a.account_id,'owner','mail_count'
         FROM public.routines r CROSS JOIN memory.channel_accounts a WHERE r.routine_id=$1 AND a.channel='mail' AND a.key=$2 AND a.read_since IS NOT NULL
         ON CONFLICT (routine_id,revision,output) DO UPDATE SET account_id=excluded.account_id
         WHERE (b.account_id,b.agent_id,b.conversation_id,b.zone,b.cron,b.holder)=(excluded.account_id,excluded.agent_id,excluded.conversation_id,excluded.zone,excluded.cron,excluded.holder)
         RETURNING id,account_id,(SELECT next_due FROM public.routines WHERE routine_id=$1)";
        let Some(row) = tx.query_opt(sql, &[&self.routine, &account]).await? else {
            return Ok(None);
        };
        let id: i64 = row.get(0);
        let first: SystemTime = row.get(2);
        let grant =
            "INSERT INTO public.mail_period_declarations AS d(binding_id,principal,first_due)
            VALUES($1,sha256(convert_to($2,'UTF8')),$3)
            ON CONFLICT (binding_id) DO UPDATE SET principal=excluded.principal
            WHERE d.principal=excluded.principal AND d.released_at IS NULL RETURNING first_due";
        let Some(grant) = tx.query_opt(grant, &[&id, &principal, &first]).await? else {
            return Ok(None);
        };
        Ok(Some(Binding {
            schedule: self.clone(),
            account,
            id,
            account_id: row.get(1),
            first: grant.get::<_, SystemTime>(0).into(),
        }))
    }
}

impl Binding {
    pub(crate) async fn current(&self, tx: &Transaction<'_>) -> Result<bool, StoreError> {
        let s = &self.schedule;
        if active(tx, &s.keeper, s.routine).await?.as_ref() != Some(s) {
            return Ok(false);
        }
        let sql="SELECT FROM memory.routine_bindings b JOIN memory.channel_accounts a USING(account_id)
            JOIN public.mail_period_declarations d ON d.binding_id=b.id AND d.released_at IS NULL
            WHERE b.id=$1 AND b.account_id=$2 AND a.key=$3 AND a.channel='mail' AND a.read_since IS NOT NULL
            AND b.conversation_id=$4 AND b.cron=$5 AND b.zone=$6 AND b.agent_id=$7 AND b.revision=$8
            AND b.routine_id=$9 AND b.holder='owner' AND b.output='mail_count' FOR SHARE OF b,a,d";
        Ok(tx
            .query_opt(
                sql,
                &[
                    &self.id,
                    &self.account_id,
                    &self.account,
                    &s.conversation,
                    &s.cron,
                    &s.zone,
                    &s.keeper.as_str(),
                    &s.revision,
                    &s.routine,
                ],
            )
            .await?
            .is_some())
    }

    fn expectation(&self, end: DateTime<Utc>) -> Option<Expectation> {
        let s = &self.schedule;
        Some(Expectation {
            keeper: s.keeper.clone(),
            routine_id: s.routine,
            revision: s.revision,
            account_id: self.account_id,
            zone: s.zone.clone(),
            start: previous_slot(&s.cron, &s.zone, end)?,
            end,
            output: "mail_count".into(),
        })
    }

    pub(crate) async fn queued(
        &self,
        tx: &Transaction<'_>,
        turn: &Turn,
    ) -> Result<Option<(Expectation, i32)>, StoreError> {
        let s = &self.schedule;
        if !turn.routine
            || turn.conversation != s.conversation
            || turn.agent != s.keeper
            || !self.current(tx).await?
        {
            return Ok(None);
        }
        let sql="SELECT f.slot,f.missed FROM public.fires f JOIN talk.turns t USING(turn_id)
            WHERE f.turn_id=$1 AND f.routine_id=$2 AND f.routine_revision=$3 AND f.dispatch='queued' AND t.state='queued'
            AND t.agent_id=$4 AND t.conversation_id=$5 FOR UPDATE OF f,t";
        let Some(row) = tx
            .query_opt(
                sql,
                &[
                    &turn.id,
                    &s.routine,
                    &s.revision,
                    &turn.agent.as_str(),
                    &turn.conversation,
                ],
            )
            .await?
        else {
            return Ok(None);
        };
        let Some(e) = self.expectation(row.get::<_, SystemTime>(0).into()) else {
            return Ok(None);
        };
        if e.end < self.first {
            return Ok(None);
        }
        Ok(Some((e, row.get(1))))
    }

    pub(crate) async fn register_due(
        &self,
        tx: &Transaction<'_>,
        turn: &Turn,
        e: &Expectation,
        missed: i32,
    ) -> Result<Status, StoreError> {
        let mut end = e.start;
        for _ in 0..missed {
            if end < self.first {
                break;
            }
            let Some(prior) = self.expectation(end) else {
                break;
            };
            if self.register(tx, &prior, turn).await? == Status::Missing {
                routine_outputs::mark_missing(tx, &prior, Gap::MissingValue).await?;
            }
            end = prior.start;
        }
        self.register(tx, e, turn).await
    }

    async fn register(
        &self,
        tx: &Transaction<'_>,
        e: &Expectation,
        turn: &Turn,
    ) -> Result<Status, StoreError> {
        let status = routine_outputs::expect(tx, e).await?;
        if status == Status::Missing {
            let sql="INSERT INTO public.mail_period_origin(period_id,routine_id,slot,turn_id)
            SELECT p.id,f.routine_id,f.slot,f.turn_id FROM memory.routine_periods p CROSS JOIN public.fires f
             WHERE p.binding_id=$1 AND p.starts_at=$2 AND p.ends_at=$3 AND f.turn_id=$4 AND f.routine_id=$5 AND f.dispatch='queued'
             ON CONFLICT DO NOTHING";
            tx.execute(
                sql,
                &[
                    &self.id,
                    &SystemTime::from(e.start),
                    &SystemTime::from(e.end),
                    &turn.id,
                    &e.routine_id,
                ],
            )
            .await?;
        }
        Ok(status)
    }

    pub(crate) async fn save(
        &self,
        tx: &Transaction<'_>,
        e: &Expectation,
        turn: &Turn,
        message: &tokio_postgres::Row,
        value: i64,
    ) -> Result<Status, StoreError> {
        let original = Original {
            kind: Kind::ToolResult,
            origin: format!("mail_count/{}/{}", e.start.timestamp(), e.end.timestamp()),
            held: Held::text(value.to_string()),
        };
        let Some(source) = sources::keep_with_id(tx, turn, message, &original).await? else {
            return Ok(Status::Held);
        };
        let sql="INSERT INTO memory.routine_evidence(period_id,agent_id,turn_id,conversation_id,account_id,source_id,holder,value)
          SELECT p.id,p.agent_id,$1,$2,$3,$4,'owner',$5 FROM memory.routine_periods p
          WHERE p.binding_id=$6 AND p.starts_at=$7 AND p.ends_at=$8 ON CONFLICT DO NOTHING";
        tx.execute(
            sql,
            &[
                &turn.id,
                &turn.conversation,
                &self.account_id,
                &source,
                &value,
                &self.id,
                &SystemTime::from(e.start),
                &SystemTime::from(e.end),
            ],
        )
        .await?;
        routine_outputs::record(tx, e, turn.id, source, value).await
    }
}

impl Binding {
    pub(crate) async fn gaps(&self, tx: &Transaction<'_>) -> Result<Vec<Expectation>, StoreError> {
        if !self.current(tx).await? {
            return Ok(Vec::new());
        }
        let sql = "SELECT starts_at, ends_at FROM memory.routine_periods p
            JOIN public.mail_period_origin o ON o.period_id=p.id
            JOIN public.fires f ON (f.routine_id,f.slot,f.turn_id)=(o.routine_id,o.slot,o.turn_id)
            WHERE binding_id=$1 AND gap IN ('read_failed','missing_value') AND f.dispatch='ended' AND f.routine_id=$2 AND f.routine_revision=$3
              AND NOT EXISTS (SELECT FROM memory.routine_records r WHERE r.period_id=p.id)
            ORDER BY ends_at";
        let mut pending = Vec::new();
        for row in tx
            .query(
                sql,
                &[&self.id, &self.schedule.routine, &self.schedule.revision],
            )
            .await?
        {
            let end = DateTime::<Utc>::from(row.get::<_, SystemTime>(1));
            if let Some(e) = self.expectation(end)
                && e.start == DateTime::<Utc>::from(row.get::<_, SystemTime>(0))
            {
                pending.push(e);
            }
        }
        Ok(pending)
    }

    pub(crate) async fn claim(
        &self,
        tx: &Transaction<'_>,
        e: &Expectation,
    ) -> Result<Option<Turn>, StoreError> {
        use crate::talk::{self, Opener, Said};
        let sql = "SELECT id FROM memory.routine_periods WHERE binding_id=$1 AND starts_at=$2 AND ends_at=$3 AND gap IN ('read_failed','missing_value') FOR UPDATE SKIP LOCKED";
        let Some(row) = tx
            .query_opt(
                sql,
                &[
                    &self.id,
                    &SystemTime::from(e.start),
                    &SystemTime::from(e.end),
                ],
            )
            .await?
        else {
            return Ok(None);
        };
        if routine_outputs::status(tx, e).await? != Status::Missing || !self.current(tx).await? {
            return Ok(None);
        }
        let Some(agent) = talk::agent(tx, &e.keeper).await? else {
            return Ok(None);
        };
        let free = "SELECT FROM talk.conversations c WHERE c.conversation_id=$1 AND NOT EXISTS (SELECT FROM talk.turns t WHERE t.conversation_id=c.conversation_id AND t.state IN ('running','queued')) FOR UPDATE SKIP LOCKED";
        if tx
            .query_opt(free, &[&self.schedule.conversation])
            .await?
            .is_none()
        {
            return Ok(None);
        }
        let period: i64 = row.get(0);
        let note = serde_json::json!({"note":true,"mail_period":period});
        let turn = talk::queue(
            tx,
            &e.keeper,
            &agent,
            self.schedule.conversation,
            Uuid::new_v4(),
            Said::Core(Opener::Routine, "Read the missed mail count."),
            Some(note),
        )
        .await?;
        Ok(Some(turn))
    }
}
