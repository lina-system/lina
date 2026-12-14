use std::time::Duration;

use lina_core::goals::{self, End, TaskKind, verify};

use super::server::{Core, GOAL_DRIVER_ON};
use super::{TaskOpts, env, eventually, join_machine, queue_one, run_info, shared};

#[tokio::test]
async fn a_failed_or_overdue_code_run_gets_one_decision_and_one_follow_up() {
    let (db, store, model) = env("code_checks").await;
    let (machine, _) = join_machine(&store, "box").await;
    let mut cases = Vec::new();
    let pushed = Some("0123456789abcdef0123456789abcdef01234567");
    for (cause, exit_code, head, overdue, reason) in [
        ("exit", Some(3), None, false, "exited with code 3"),
        ("exit", None, pushed, false, "no exit code"),
        (
            "stopped",
            Some(0),
            pushed,
            false,
            "stopped: the run did not exit cleanly",
        ),
        (
            "timeout",
            None,
            pushed,
            false,
            "timeout: the run did not exit cleanly",
        ),
        ("exit", Some(0), None, false, "no branch head was pushed"),
        (
            "exit",
            Some(0),
            Some("0123abcd"),
            false,
            "no branch head was pushed",
        ),
        ("exit", Some(0), pushed, true, "timed out after"),
    ] {
        let opts = TaskOpts {
            kind: TaskKind::Code {
                repo: "example/chairs".into(),
                base: None,
            },
            ..Default::default()
        };
        let (_, task, run) = queue_one(&store, reason, opts).await;
        shared(&store, async |tx| {
            let lease = Duration::from_secs(600);
            let claim = goals::run_claim(tx, machine, &["worker".into()], &[], lease).await?.unwrap();
            assert_eq!(claim.run, run);
            let end = End { cause, exit_code, result: None, head };
            assert!(goals::run_end(tx, run, claim.claim, end).await?);
            if overdue {
                tx.execute("UPDATE goals.runs SET state_at = now() - interval '6 minutes' WHERE run_id = $1", &[&run.0]).await?;
            }
            Ok(())
        }).await;
        cases.push((task, run, reason, overdue));
    }
    verify::drive(&store, &std::env::temp_dir(), None).await;
    for (_, run, reason, overdue) in &cases {
        let (state, cause, ..) = run_info(&store, *run).await;
        assert_eq!(state, "rejected");
        assert!(cause.contains(reason), "{cause}");
        if *overdue {
            let seconds = cause
                .strip_prefix("verification timed out after ")
                .and_then(|s| s.strip_suffix(" seconds"))
                .unwrap()
                .parse::<i64>()
                .unwrap();
            assert!(seconds >= 360, "{cause}");
        }
        verify::one(&store, &std::env::temp_dir(), *run, None)
            .await
            .unwrap();
        let (again, recorded, ..) = run_info(&store, *run).await;
        assert_eq!((again, recorded), (state, cause));
        let events = shared(&store, async |tx| {
            let sql = "SELECT count(*) FROM public.events WHERE source = 'goals' AND kind = 'run' AND id = $1";
            Ok(tx.query_one(sql, &[&run.0.to_string()]).await?.get::<_, i64>(0))
        }).await;
        assert_eq!(events, 4, "queue, claim, end, decision");
    }
    let _core = Core::start_with_args(&db, &model, GOAL_DRIVER_ON);
    for (task, _, reason, _) in cases {
        let rows = eventually("no follow-up", async || {
            let sql = "SELECT state, started_by, verified_by, brief FROM goals.runs WHERE task_id = $1 ORDER BY attempt";
            let rows = shared(&store, async |tx| Ok(tx.query(sql, &[&task.0]).await?)).await;
            (rows.len() > 1).then_some(rows)
        }).await;
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].get::<_, &str>("verified_by"), "core");
        assert_eq!(rows[1].get::<_, &str>("state"), "queued");
        assert_eq!(rows[1].get::<_, &str>("started_by"), "rule");
        assert!(rows[1].get::<_, &str>("brief").contains(reason));
    }
    assert!(model.requests().is_empty());
}
