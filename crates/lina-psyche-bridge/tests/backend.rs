// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
//! Psyche's shared backend at the pinned commit, before LINA keeps its records in PostgreSQL.

use psyche_system::backend::clock::{Clock, Misfire, Plan, When};
use psyche_system::backend::store::FileStore;
use psyche_system::types::At;

const HOUR: u64 = 3_600_000;

#[tokio::test]
async fn a_morning_schedule_fires_once_also_after_a_restart() {
    let folder = tempfile::tempdir().unwrap();
    let plan = || {
        let when = When::Cron {
            expression: "0 6 * * *".into(),
            zone: "Asia/Seoul".into(),
        };
        Plan::new(when, Misfire::CoalesceOne)
    };
    // 06:00 in Seoul is 21:00 UTC of the day before.
    let morning = At(21 * HOUR);
    {
        let store = FileStore::open(folder.path()).unwrap();
        let clock = Clock::new(&store);
        clock.put("morning", plan(), At(0)).await.unwrap();
        let early = clock.poll(At(morning.0 - 1)).await.unwrap();
        assert!(early.fires.is_empty());
        let due = clock.poll(morning).await.unwrap();
        assert_eq!(due.fires.len(), 1);
        clock.finish(&due.fires[0].id).await.unwrap();
    }
    let store = FileStore::open(folder.path()).unwrap();
    let clock = Clock::new(&store);
    clock.put("morning", plan(), morning).await.unwrap();
    assert!(clock.poll(morning).await.unwrap().fires.is_empty());
}
