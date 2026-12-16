use crate::{db_init, open_conv, owner, scoped, store};
use chrono::Duration;
use lina_core::memory::routine_outputs::{
    Expectation, Gap, Status, expect, mark_missing, record, status,
};
use lina_core::store::AgentId;
use uuid::Uuid;

#[tokio::test]
async fn only_the_bound_periods_live_owner_evidence_can_fill_a_gap() {
    let db = db_init("routine_outputs", &["alpha", "beta"]);
    let c = owner(&db).await;
    let s = store(&db, 3).await;
    let conv = open_conv(&c, "alpha", "app").await;
    let routine = Uuid::new_v4();
    let turn = Uuid::new_v4();
    let account: i64 = q1!(
        c,
        "INSERT INTO memory.channel_accounts(channel,key,read_since) VALUES ('mail','fixture',now()) RETURNING account_id"
    );
    ex!(c,"INSERT INTO public.routines(routine_id,keeper,conversation_id,name,cron,zone,prompt,next_due)
        VALUES ($1,'alpha',$2,'daily','0 0 * * *','America/New_York','daily','2026-03-09 04:00Z')",routine,conv);
    let e = Expectation {
        keeper: AgentId::new("alpha"),
        routine_id: routine,
        revision: 1,
        account_id: account,
        zone: "America/New_York".into(),
        start: "2026-03-08T05:00:00Z".parse().unwrap(),
        end: "2026-03-09T04:00:00Z".parse().unwrap(),
        output: "count".into(),
    };
    assert_eq!(
        scoped(&s, "alpha", async |tx| expect(tx, &e).await).await,
        Status::Held
    );
    ex!(c,"INSERT INTO memory.routine_bindings (routine_id,revision,agent_id,conversation_id,cron,zone,account_id,holder,output)
        SELECT routine_id,routine_revision,keeper,conversation_id,cron,zone,$2,'owner','count' FROM public.routines WHERE routine_id=$1",routine,account);
    assert_eq!(
        scoped(&s, "alpha", async |tx| expect(tx, &e).await).await,
        Status::Missing
    );
    assert_eq!(
        scoped(&s, "beta", async |tx| status(tx, &e).await).await,
        Status::Held
    );
    ex!(c,"INSERT INTO public.fires(routine_id,slot,missed,dispatch,check_id,check_deadline,outcome,routine_revision)
        VALUES ($1,'2026-03-08 05:00Z',0,'skipped',gen_random_uuid(),now(),'skipped_by_check',1)",routine);
    let missing = async || {
        assert_eq!(
            scoped(&s, "alpha", async |tx| status(tx, &e).await).await,
            Status::Missing
        )
    };
    missing().await;
    ex!(
        c,
        "INSERT INTO talk.turns(turn_id,agent_id,conversation_id,state,model,reasoning_effort) VALUES ($1,'alpha',$2,'running','test','medium')",
        turn,
        conv
    );
    ex!(
        c,
        "INSERT INTO public.fires(routine_id,slot,missed,dispatch,turn_id,routine_revision) VALUES ($1,'2026-03-09 04:00Z',0,'started',$2,1)",
        routine,
        turn
    );
    missing().await;
    ex!(
        c,
        "UPDATE talk.turns SET state='complete' WHERE turn_id=$1",
        turn
    );
    missing().await;
    ex!(c,"WITH room AS (INSERT INTO memory.channel_rooms(account_id,key) VALUES ($1,'inbox') RETURNING room_id)
        INSERT INTO memory.channel_messages(room_id,key,sender,ts,text,live) SELECT room_id,'m',$1,'2026-03-08 12:00Z','0',true FROM room",account);
    missing().await;
    let source:i64=q1!(c,"WITH msg AS (INSERT INTO talk.messages(uid,source,agent_id,role,content,content_sha256,turn_id)
        VALUES ('alpha:result','agent','alpha','tool','0','x',$1) RETURNING message_id)
        INSERT INTO memory.sources(agent_id,turn_id,message_id,kind,origin,sha256,bytes,body)
        SELECT 'alpha',$1,message_id,'tool_result','fixture',encode(sha256('0'),'hex'),1,'0' FROM msg RETURNING source_id",turn);
    scoped(&s, "alpha", async |tx| {
        assert_eq!(record(tx, &e, turn, source, 0).await?, Status::Held);
        assert_eq!(
            mark_missing(tx, &e, Gap::MissingValue).await?,
            Status::Missing
        );
        Ok(())
    })
    .await;
    let gap: String = q1!(c, "SELECT gap FROM memory.routine_periods");
    assert_eq!(gap, "missing_value");
    let proof = "INSERT INTO memory.routine_evidence(period_id,agent_id,turn_id,source_id,holder,value,conversation_id,account_id)
        SELECT id,agent_id,$1,$2,$3,$4,$5,$6 FROM memory.routine_periods";
    for (holder, value) in [("group:1", Some(0_i64)), ("owner", None)] {
        let err = c
            .execute(proof, &[&turn, &source, &holder, &value, &conv, &account])
            .await
            .unwrap_err();
        assert!(matches!(
            err.code(),
            Some(
                &tokio_postgres::error::SqlState::CHECK_VIOLATION
                    | &tokio_postgres::error::SqlState::NOT_NULL_VIOLATION
            )
        ));
    }
    ex!(c, proof, turn, source, "owner", 0_i64, conv, account + 1);
    let submit = async || {
        scoped(&s, "alpha", async |tx| {
            record(tx, &e, turn, source, 0).await
        })
        .await
    };
    assert_eq!(submit().await, Status::Held);
    ex!(
        c,
        "UPDATE memory.routine_evidence SET account_id=$1,conversation_id=gen_random_uuid()",
        account
    );
    assert_eq!(submit().await, Status::Held);
    ex!(
        c,
        "UPDATE memory.routine_evidence SET conversation_id=$1",
        conv
    );
    let next = Expectation {
        start: e.end,
        end: e.end + Duration::days(1),
        ..e.clone()
    };
    scoped(&s, "alpha", async |tx| {
        for wrong in [
            Expectation {
                account_id: account + 1,
                ..e.clone()
            },
            Expectation {
                revision: 2,
                ..e.clone()
            },
            Expectation {
                output: "other".into(),
                ..e.clone()
            },
            Expectation {
                zone: "UTC".into(),
                ..e.clone()
            },
            Expectation {
                keeper: AgentId::new("beta"),
                ..e.clone()
            },
        ] {
            assert_eq!(record(tx, &wrong, turn, source, 0).await?, Status::Held);
        }
        assert_eq!(expect(tx, &next).await?, Status::Missing);
        assert_eq!(record(tx, &next, turn, source, 0).await?, Status::Held);
        assert_eq!(
            mark_missing(tx, &next, Gap::Unrecoverable).await?,
            Status::Unrecoverable
        );
        assert_eq!(
            record(tx, &e, Uuid::new_v4(), source, 0).await?,
            Status::Held
        );
        assert_eq!(record(tx, &e, turn, source + 1, 0).await?, Status::Held);
        assert_eq!(record(tx, &e, turn, source, 1).await?, Status::Held);
        assert_eq!(status(tx, &e).await?, Status::Missing);
        Ok(())
    })
    .await;
    let (first, second) = tokio::join!(submit(), submit());
    assert_eq!(first, second);
    let Status::Backfilled(id) = first else {
        panic!("{first:?}")
    };
    let actual: i64 = q1!(
        c,
        "SELECT value FROM memory.routine_records WHERE id=$1",
        id
    );
    assert_eq!(actual, 0);
    assert_eq!(cnt!(c, "memory.routine_records"), 1);
    let visible: bool = q1!(
        c,
        "SELECT has_column_privilege('lina_app','memory.routine_records','value','SELECT')"
    );
    assert!(!visible);
    ex!(
        c,
        "UPDATE public.routines SET routine_revision=2, cron='0 1 * * *' WHERE routine_id=$1",
        routine
    );
    assert_eq!(
        scoped(&s, "alpha", async |tx| status(tx, &e).await).await,
        first
    );
    ex!(
        c,
        "UPDATE talk.messages SET forgotten_at=now() WHERE turn_id=$1",
        turn
    );
    assert_eq!(
        scoped(&s, "alpha", async |tx| status(tx, &e).await).await,
        Status::Held
    );
}
