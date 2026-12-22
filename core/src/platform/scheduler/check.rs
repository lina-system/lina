use std::path::Path;
use std::time::{Duration, SystemTime};

use uuid::Uuid;

use super::{Decision, Due, Fire, event, lock, routine, script};
use crate::store::{AgentId, Store, StoreError, Transaction};
use crate::talk::{self, Opener, Said, Turn};

const CLAIM: &str = "INSERT INTO public.fires
    (routine_id, slot, missed, gap_from, gap_to, fired_at, routine_revision, dispatch, check_id, check_deadline)
    VALUES ($1, $2, $3, $4, $5, $6, $7, 'checking', $8, clock_timestamp() + interval '60 seconds')";
const REMAINING: &str = "SELECT extract(epoch FROM check_deadline - clock_timestamp())::float8
    FROM public.fires WHERE check_id = $1 AND dispatch = 'checking'";
const EXPIRED: &str =
    "SELECT f.check_id, r.keeper FROM public.fires f JOIN public.routines r USING (routine_id)
    WHERE f.dispatch = 'checking' AND f.check_deadline <= clock_timestamp()";
const RESOLVE: &str = "WITH decision AS MATERIALIZED (
    SELECT f.check_id, $3 AND clock_timestamp() < f.check_deadline AS skip
    FROM public.fires f JOIN public.routines r USING (routine_id)
    WHERE f.check_id = $1 AND f.dispatch = 'checking' AND r.keeper = $2
      AND (
          (r.kind = 'routine' AND r.state = 'on')
          OR (r.kind = 'monitor' AND r.state = 'watching' AND r.monitor_deadline > clock_timestamp())
      )
      AND f.routine_revision = r.routine_revision)
    UPDATE public.fires f SET dispatch = CASE WHEN d.skip THEN 'skipped' ELSE 'queued' END,
        outcome = CASE WHEN d.skip THEN 'skipped_by_check' END,
        turn_id = CASE WHEN NOT d.skip THEN gen_random_uuid() END
    FROM decision d, public.routines r
    WHERE f.check_id = d.check_id AND f.dispatch = 'checking' AND r.routine_id = f.routine_id
    RETURNING f.routine_id, f.turn_id, r.conversation_id, r.kind, r.prompt, f.routine_revision,
        r.monitor_reason, r.monitor_measure, r.monitor_direction, r.monitor_threshold, r.monitor_unit, r.monitor_deadline,
        r.name, r.stop_condition";

#[derive(Clone)]
pub struct Check {
    id: Uuid,
    keeper: AgentId,
    routine: Uuid,
    name: String,
    mail: Option<super::period::CheckedMail>,
}

impl Check {
    pub(super) async fn claim(
        tx: &Transaction<'_>,
        due: &Due,
        fire: Fire,
        name: &str,
    ) -> Result<Self, StoreError> {
        let id = Uuid::new_v4();
        let gap_from = fire.gap_from.map(SystemTime::from);
        let gap_to = fire.gap_to.map(SystemTime::from);
        tx.execute(
            CLAIM,
            &[
                &due.routine.0,
                &SystemTime::from(fire.slot),
                &fire.missed,
                &gap_from,
                &gap_to,
                &SystemTime::from(fire.at),
                &due.revision,
                &id,
            ],
        )
        .await?;
        Ok(Self {
            id,
            keeper: due.keeper.clone(),
            routine: due.routine.0,
            name: name.to_owned(),
            mail: super::period::CheckedMail::at_claim(tx, due, fire).await?,
        })
    }

    async fn remaining(&self, store: &Store) -> Result<Option<Duration>, StoreError> {
        store
            .shared(async |tx| {
                Ok(tx
                    .query_opt(REMAINING, &[&self.id])
                    .await?
                    .map(|row| Duration::from_secs_f64(row.get::<_, f64>(0).clamp(0., 60.))))
            })
            .await
    }

    pub async fn run(
        &self,
        store: &Store,
        home: &Path,
        program: &Path,
    ) -> Result<Decision, StoreError> {
        let Some(left) = self.remaining(store).await? else {
            return Ok(Decision::Wake);
        };
        let poll_for_claim_loss = async {
            loop {
                tokio::time::sleep(Duration::from_millis(250)).await;
                if self.remaining(store).await?.is_none() {
                    return Ok(Decision::Wake);
                }
            }
        };
        tokio::select! {
            decision = script::supervise(program, home, &self.name, self.routine, left) => Ok(decision),
            stopped = poll_for_claim_loss => stopped,
        }
    }

    pub async fn finish(
        &self,
        store: &Store,
        decision: Decision,
    ) -> Result<Option<Turn>, StoreError> {
        resolve(store, &self.keeper, self.id, decision, self.mail.as_ref()).await
    }
}

async fn resolve(
    store: &Store,
    keeper: &AgentId,
    id: Uuid,
    decision: Decision,
    mail: Option<&super::period::CheckedMail>,
) -> Result<Option<Turn>, StoreError> {
    store
        .scoped(keeper, async |tx| {
            lock(tx).await?;
            let Some(agent) = talk::agent(tx, keeper).await? else {
                return Ok(None);
            };
            let Some(row) = tx
                .query_opt(
                    RESOLVE,
                    &[&id, &keeper.as_str(), &(decision == Decision::Skip)],
                )
                .await?
            else {
                return Ok(None);
            };
            event(tx, row.get(0)).await?;
            let Some(turn) = row.get(1) else {
                if let Some(mail) = mail {
                    mail.skipped(tx, row.get(5)).await?;
                }
                return Ok(None);
            };
            let kind = routine::RoutineKind::parse(row.get::<_, &str>(3))
                .unwrap_or(routine::RoutineKind::Routine);
            let monitor = match (
                row.get::<_, Option<&str>>(6),
                row.get::<_, Option<&str>>(7),
                row.get::<_, Option<&str>>(8)
                    .and_then(routine::Direction::parse),
                row.get::<_, Option<f64>>(9),
                row.get::<_, Option<&str>>(10),
                row.get::<_, Option<SystemTime>>(11),
            ) {
                (
                    Some(reason),
                    Some(measure),
                    Some(direction),
                    Some(threshold),
                    Some(unit),
                    Some(deadline),
                ) => Some(routine::MonitorSpec {
                    reason,
                    measure,
                    direction,
                    threshold,
                    unit,
                    deadline: deadline.into(),
                }),
                _ => None,
            };
            let prompt =
                routine::instruction_for(kind, row.get(12), row.get(4), monitor, row.get(13));
            talk::queue(
                tx,
                keeper,
                &agent,
                row.get(2),
                turn,
                Said::Core(Opener::Routine, &prompt),
                None,
            )
            .await
            .map(Some)
        })
        .await
}

pub async fn recover(store: &Store) -> Result<Vec<Turn>, StoreError> {
    let expired = store
        .shared(async |tx| Ok(tx.query(EXPIRED, &[]).await?))
        .await?;
    let mut turns = Vec::new();
    for row in expired {
        let keeper = AgentId::new(row.get::<_, String>(1));
        match resolve(store, &keeper, row.get(0), Decision::Wake, None).await {
            Ok(turn) => turns.extend(turn),
            Err(error) => crate::store::report(&error),
        }
    }
    Ok(turns)
}

pub(crate) async fn pending(store: &Store) -> Result<Vec<Turn>, StoreError> {
    let sql =
        "SELECT DISTINCT r.keeper FROM public.routines r JOIN public.fires f USING (routine_id)
               WHERE f.dispatch = 'queued'";
    let keepers = store
        .shared(async |tx| Ok(tx.query(sql, &[]).await?))
        .await?;
    let mut turns = Vec::new();
    for row in keepers {
        let keeper = AgentId::new(row.get::<_, String>(0));
        turns.extend(
            store
                .scoped(&keeper, async |tx| {
                    talk::pending_routines(tx, &keeper).await
                })
                .await?,
        );
    }
    Ok(turns)
}
