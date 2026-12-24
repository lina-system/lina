use super::routine_outputs::Expectation;
use crate::channels::records::ACCOUNTS;
use crate::store::{AgentId, StoreError, Transaction};
use std::time::SystemTime;
use uuid::Uuid;

pub(crate) async fn find(
    tx: &Transaction<'_>,
    routine: Uuid,
    keeper: &AgentId,
    conversation: Uuid,
    revision: i64,
    account: &str,
) -> Result<Option<i64>, StoreError> {
    let sql = format!("SELECT b.id FROM memory.routine_bindings b JOIN ({ACCOUNTS}) a USING(account_id)
WHERE b.routine_id=$1 AND b.agent_id=$2 AND b.conversation_id=$3 AND b.revision=$4 AND b.holder='owner' AND b.output='mail_count'
AND a.channel='mail' AND a.key=$5");
    Ok(tx
        .query_opt(
            &sql,
            &[
                &routine,
                &keeper.as_str(),
                &conversation,
                &revision,
                &account,
            ],
        )
        .await?
        .map(|r| r.get(0)))
}

pub(crate) async fn bound_account(
    tx: &Transaction<'_>,
    routine: Uuid,
    revision: i64,
) -> Result<Option<i64>, StoreError> {
    let sql = "SELECT account_id FROM memory.routine_bindings WHERE routine_id=$1 AND revision=$2 AND output='mail_count'";
    Ok(tx
        .query_opt(sql, &[&routine, &revision])
        .await?
        .map(|row| row.get(0)))
}

pub(crate) struct MailCount<'a> {
    pub routine: Uuid,
    pub revision: i64,
    pub keeper: &'a AgentId,
    pub conversation: Uuid,
    pub cron: &'a str,
    pub zone: &'a str,
    pub account: &'a str,
}
impl MailCount<'_> {
    pub(crate) async fn bind(
        &self,
        tx: &Transaction<'_>,
    ) -> Result<Option<(i64, i64)>, StoreError> {
        let sql = format!("INSERT INTO memory.routine_bindings AS b(routine_id,revision,agent_id,conversation_id,cron,zone,account_id,holder,output)
SELECT $1,$2,$3,$4,$5,$6,a.account_id,'owner','mail_count' FROM ({ACCOUNTS}) a WHERE a.channel='mail' AND a.key=$7 AND a.read_since IS NOT NULL
ON CONFLICT (routine_id,revision,output) DO UPDATE SET account_id=excluded.account_id
         WHERE (b.account_id,b.agent_id,b.conversation_id,b.zone,b.cron,b.holder)=(excluded.account_id,excluded.agent_id,excluded.conversation_id,excluded.zone,excluded.cron,excluded.holder)
         RETURNING id,account_id");
        Ok(tx
            .query_opt(
                &sql,
                &[
                    &self.routine,
                    &self.revision,
                    &self.keeper.as_str(),
                    &self.conversation,
                    &self.cron,
                    &self.zone,
                    &self.account,
                ],
            )
            .await?
            .map(|r| (r.get(0), r.get(1))))
    }

    pub(crate) async fn current(
        &self,
        tx: &Transaction<'_>,
        id: i64,
        account_id: i64,
    ) -> Result<bool, StoreError> {
        let sql = format!("SELECT FROM memory.routine_bindings b JOIN ({ACCOUNTS}) a USING(account_id)
            WHERE b.id=$1 AND b.account_id=$2 AND a.key=$3 AND a.channel='mail' AND a.read_since IS NOT NULL
            AND b.conversation_id=$4 AND b.cron=$5 AND b.zone=$6 AND b.agent_id=$7 AND b.revision=$8
            AND b.routine_id=$9 AND b.holder='owner' AND b.output='mail_count' FOR SHARE OF b,a");
        Ok(tx
            .query_opt(
                &sql,
                &[
                    &id,
                    &account_id,
                    &self.account,
                    &self.conversation,
                    &self.cron,
                    &self.zone,
                    &self.keeper.as_str(),
                    &self.revision,
                    &self.routine,
                ],
            )
            .await?
            .is_some())
    }
}

pub(crate) async fn period_id(
    tx: &Transaction<'_>,
    binding: i64,
    e: &Expectation,
) -> Result<Option<i64>, StoreError> {
    let sql =
        "SELECT id FROM memory.routine_periods WHERE binding_id=$1 AND starts_at=$2 AND ends_at=$3";
    Ok(tx
        .query_opt(
            sql,
            &[
                &binding,
                &SystemTime::from(e.start),
                &SystemTime::from(e.end),
            ],
        )
        .await?
        .map(|r| r.get(0)))
}

pub(crate) async fn evidence(
    tx: &Transaction<'_>,
    binding: i64,
    e: &Expectation,
    turn: Uuid,
    conversation: Uuid,
    source: i64,
    value: i64,
) -> Result<(), StoreError> {
    let sql="INSERT INTO memory.routine_evidence(period_id,agent_id,turn_id,conversation_id,account_id,source_id,holder,value)
          SELECT p.id,p.agent_id,$1,$2,$3,$4,'owner',$5 FROM memory.routine_periods p
          WHERE p.binding_id=$6 AND p.starts_at=$7 AND p.ends_at=$8 ON CONFLICT DO NOTHING";
    tx.execute(
        sql,
        &[
            &turn,
            &conversation,
            &e.account_id,
            &source,
            &value,
            &binding,
            &SystemTime::from(e.start),
            &SystemTime::from(e.end),
        ],
    )
    .await?;

    Ok(())
}

pub(crate) async fn gaps(
    tx: &Transaction<'_>,
    binding: i64,
) -> Result<Vec<(i64, SystemTime, SystemTime)>, StoreError> {
    let sql = "SELECT p.id, starts_at, ends_at FROM memory.routine_periods p
WHERE binding_id=$1 AND gap IN ('read_failed','missing_value')
AND NOT EXISTS (SELECT FROM memory.routine_records r WHERE r.period_id=p.id) ORDER BY ends_at";
    Ok(tx
        .query(sql, &[&binding])
        .await?
        .iter()
        .map(|r| (r.get(0), r.get(1), r.get(2)))
        .collect())
}

pub(crate) async fn claim(
    tx: &Transaction<'_>,
    binding: i64,
    e: &Expectation,
) -> Result<Option<i64>, StoreError> {
    let sql = "SELECT id FROM memory.routine_periods WHERE binding_id=$1 AND starts_at=$2 AND ends_at=$3 AND gap IN ('read_failed','missing_value') FOR UPDATE SKIP LOCKED";

    Ok(tx
        .query_opt(
            sql,
            &[
                &binding,
                &SystemTime::from(e.start),
                &SystemTime::from(e.end),
            ],
        )
        .await?
        .map(|r| r.get(0)))
}
