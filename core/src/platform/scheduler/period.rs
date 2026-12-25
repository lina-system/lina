use super::cron::previous_slot;
use crate::memory::{
    mail_period::{self, MailCount},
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
    pub reader: crate::settings::ChannelReaderConfig,
    last_mail_change: Option<i32>,
}

pub(crate) async fn active(
    tx: &Transaction<'_>,
    keeper: &AgentId,
    routine: Uuid,
) -> Result<Option<Schedule>, StoreError> {
    let sql="SELECT r.conversation_id,r.routine_revision,r.cron,r.zone,s.settings #> '{channel_readers,mail}',
       (SELECT max(prev.rev) FROM public.settings prev WHERE prev.rev<s.rev AND
         (prev.settings #> '{channels,mail}' IS DISTINCT FROM 'true'::jsonb OR
          prev.settings #> '{channel_readers,mail}' IS DISTINCT FROM s.settings #> '{channel_readers,mail}'))
       FROM public.routines r
       CROSS JOIN (SELECT rev,settings FROM public.settings ORDER BY rev DESC LIMIT 1) s
       WHERE r.keeper=$1 AND r.routine_id=$2 AND r.state='on' AND r.job IS NULL
       AND s.settings #> '{channels,mail}'='true'::jsonb AND s.settings #> '{channel_readers,mail}' IS NOT NULL FOR SHARE OF r";
    if crate::talk::agent(tx, keeper).await?.is_none() {
        return Ok(None);
    }
    let Some(r) = tx.query_opt(sql, &[&keeper.as_str(), &routine]).await? else {
        return Ok(None);
    };
    if !crate::talk::period::app_matches(tx, keeper, r.get(0)).await? {
        return Ok(None);
    }
    let Ok(reader) = serde_json::from_value(r.get(4)) else {
        return Ok(None);
    };
    Ok(Some(Schedule {
        routine,
        keeper: keeper.clone(),
        conversation: r.get(0),
        revision: r.get(1),
        cron: r.get(2),
        zone: r.get(3),
        reader,
        last_mail_change: r.get(5),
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
    let sql = "SELECT conversation_id,routine_revision FROM public.routines WHERE routine_id=$1 AND keeper=$2 FOR UPDATE";
    let Some(row) = tx.query_opt(sql, &[&id, &keeper.as_str()]).await? else {
        return Ok(false);
    };
    let current: i64 = row.get(1);
    let Some(binding) = mail_period::find(tx, id, keeper, row.get(0), revision, account).await?
    else {
        return Ok(false);
    };
    let sql = "SELECT released_at IS NOT NULL FROM public.mail_period_declarations WHERE binding_id=$1 AND principal=sha256(convert_to($2,'UTF8')) FOR UPDATE";
    let Some(grant) = tx.query_opt(sql, &[&binding, &principal]).await? else {
        return Ok(false);
    };
    if grant.get::<_, bool>(0) {
        return Ok(
            current == revision + 1 && mail_period::bound_account(tx, id, current).await?.is_none()
        );
    }
    if current != revision {
        return Ok(false);
    }
    tx.execute("UPDATE public.mail_period_declarations SET released_at=clock_timestamp() WHERE binding_id=$1",&[&binding]).await?;
    tx.execute(
        "UPDATE public.routines SET routine_revision=routine_revision+1 WHERE routine_id=$1",
        &[&id],
    )
    .await?;
    // Only the count was released. The pending check still owns its slot and prompt.
    tx.execute(
        "UPDATE public.fires SET routine_revision=routine_revision+1
         WHERE routine_id=$1 AND dispatch='checking' AND routine_revision=$2",
        &[&id, &revision],
    )
    .await?;
    super::event(tx, id).await?;
    Ok(true)
}

// A declaration made while a check is running starts at the next slot.
#[derive(Clone)]
pub(super) struct CheckedMail {
    due: super::Due,
    fire: super::Fire,
    account_id: i64,
}

impl CheckedMail {
    pub(super) async fn at_claim(
        tx: &Transaction<'_>,
        due: &super::Due,
        fire: super::Fire,
    ) -> Result<Option<Self>, StoreError> {
        Ok(mail_period::bound_account(tx, due.routine.0, due.revision)
            .await?
            .map(|account_id| Self {
                due: due.clone(),
                fire,
                account_id,
            }))
    }

    pub(super) async fn skipped(
        &self,
        tx: &Transaction<'_>,
        revision: i64,
    ) -> Result<(), StoreError> {
        let d = &self.due;
        if revision != d.revision {
            return Ok(());
        }
        let Some(cron) = d.cron.as_deref() else {
            return Ok(());
        };
        let mut end = self.fire.slot;
        for _ in 0..=self.fire.missed {
            let Some(start) = previous_slot(cron, &d.zone, end) else {
                break;
            };
            let e = Expectation {
                keeper: d.keeper.clone(),
                routine_id: d.routine.0,
                revision,
                account_id: self.account_id,
                zone: d.zone.clone(),
                start,
                end,
                output: "mail_count".into(),
            };
            if routine_outputs::expect(tx, &e).await? == Status::Missing {
                routine_outputs::mark_missing(tx, &e, Gap::MissingValue).await?;
            }
            end = start;
        }
        Ok(())
    }
}

#[derive(Clone)]
pub(crate) struct Binding {
    pub schedule: Schedule,
    pub account_id: i64,
    pub account: String,
    pub progress: crate::channels::readers::mail::period::Progress,
    id: i64,
    first: DateTime<Utc>,
}

impl Schedule {
    fn mail_count<'a>(&'a self, account: &'a str) -> MailCount<'a> {
        MailCount {
            routine: self.routine,
            revision: self.revision,
            keeper: &self.keeper,
            conversation: self.conversation,
            cron: &self.cron,
            zone: &self.zone,
            account,
        }
    }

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
        let Some((id, account_id)) = self.mail_count(&account).bind(tx).await? else {
            return Ok(None);
        };
        let grant =
            "INSERT INTO public.mail_period_declarations AS d(binding_id,principal,first_due)
            SELECT $1,sha256(convert_to($2,'UTF8')),next_due FROM public.routines WHERE routine_id=$3
            ON CONFLICT (binding_id) DO UPDATE SET principal=excluded.principal
            WHERE d.principal=excluded.principal AND d.released_at IS NULL RETURNING first_due";
        let Some(grant) = tx
            .query_opt(grant, &[&id, &principal, &self.routine])
            .await?
        else {
            return Ok(None);
        };
        Ok(Some(Binding {
            schedule: self.clone(),
            account,
            id,
            account_id,
            progress: Default::default(),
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
        let sql = "SELECT FROM public.mail_period_declarations WHERE binding_id=$1 AND released_at IS NULL FOR SHARE";
        Ok(tx.query_opt(sql, &[&self.id]).await?.is_some()
            && s.mail_count(&self.account)
                .current(tx, self.id, self.account_id)
                .await?)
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
        let sql = "SELECT slot,missed FROM public.fires WHERE turn_id=$1 AND routine_id=$2 AND routine_revision=$3 AND dispatch='queued' FOR UPDATE";
        let Some(row) = tx
            .query_opt(sql, &[&turn.id, &s.routine, &s.revision])
            .await?
        else {
            return Ok(None);
        };
        if !crate::talk::period::lock_queued(tx, turn).await? {
            return Ok(None);
        }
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
            let Some(period) = mail_period::period_id(tx, self.id, e).await? else {
                return Ok(Status::Held);
            };
            let sql="INSERT INTO public.mail_period_origin(period_id,routine_id,slot,turn_id)
SELECT $1,routine_id,slot,turn_id FROM public.fires WHERE turn_id=$2 AND routine_id=$3 AND dispatch='queued' ON CONFLICT DO NOTHING";
            tx.execute(sql, &[&period, &turn.id, &e.routine_id]).await?;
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
            final_url: None,
            feed: None,
        };
        let Some(source) = sources::keep_with_id(tx, turn, message, &original).await? else {
            return Ok(Status::Held);
        };
        mail_period::evidence(tx, self.id, e, turn.id, turn.conversation, source, value).await?;
        routine_outputs::record(tx, e, turn.id, source, value).await
    }
}

impl Binding {
    pub(crate) async fn gaps(&self, tx: &Transaction<'_>) -> Result<Vec<Expectation>, StoreError> {
        if !self.current(tx).await? {
            return Ok(Vec::new());
        }
        let gaps = mail_period::gaps(tx, self.id).await?;
        let Some(first) = gaps.first() else {
            return Ok(Vec::new());
        };
        let ids: Vec<_> = gaps.iter().map(|g| g.0).collect();
        let sql="SELECT o.period_id FROM public.mail_period_origin o JOIN public.fires f ON (f.routine_id,f.slot,f.turn_id)=(o.routine_id,o.slot,o.turn_id)
WHERE o.period_id=ANY($1) AND f.dispatch='ended' AND f.routine_id=$2 AND f.routine_revision=$3";
        let ended: std::collections::HashSet<i64> = tx
            .query(
                sql,
                &[&ids, &self.schedule.routine, &self.schedule.revision],
            )
            .await?
            .iter()
            .map(|r| r.get(0))
            .collect();
        // A skipped fire has no turn. Its slot and missed count describe the periods it covered.
        let mut skipped = std::collections::HashSet::new();
        let sql = "SELECT slot,missed FROM public.fires WHERE routine_id=$1 AND routine_revision=$2 AND dispatch='skipped' AND outcome='skipped_by_check' AND slot >= $3";
        for row in tx
            .query(
                sql,
                &[&self.schedule.routine, &self.schedule.revision, &first.2],
            )
            .await?
        {
            let mut end = row.get::<_, SystemTime>(0);
            skipped.insert(end);
            for _ in 0..row.get::<_, i32>(1) {
                let Some(e) = self.expectation(end.into()) else {
                    break;
                };
                end = e.start.into();
                skipped.insert(end);
            }
        }
        let mut pending = Vec::new();
        for (id, start, end) in gaps {
            if (ended.contains(&id) || skipped.contains(&end))
                && let Some(e) = self.expectation(end.into())
                && e.start == DateTime::<Utc>::from(start)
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
        let Some(period) = mail_period::claim(tx, self.id, e).await? else {
            return Ok(None);
        };
        if routine_outputs::status(tx, e).await? != Status::Missing || !self.current(tx).await? {
            return Ok(None);
        }
        let Some(agent) = talk::agent(tx, &e.keeper).await? else {
            return Ok(None);
        };
        if !talk::period::lock_idle(tx, self.schedule.conversation).await? {
            return Ok(None);
        }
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
