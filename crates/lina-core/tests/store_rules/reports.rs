//! The reports' store rules (migrations 0025, 0030): every agent keeps to its own reports, and no version is lost.

use tokio_postgres::error::SqlState;

use crate::{connect, support};

#[tokio::test]
async fn migration_0025_runs_again_and_every_reports_table_forces_the_agent_row_policy() {
    let database = support::database("brain_reports_rls");
    let owner = connect(&database.owner_dsn()).await;

    owner
        .batch_execute(include_str!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../services/store/migrations/0025_report.sql"
        )))
        .await
        .unwrap();

    let tables: Vec<(String, bool, bool)> = owner
        .query(
            "SELECT c.relname, c.relrowsecurity, c.relforcerowsecurity
             FROM pg_policy p JOIN pg_class c ON c.oid = p.polrelid JOIN pg_namespace n ON n.oid = c.relnamespace
             WHERE n.nspname = 'reports' AND p.polname = 'lina_agent_rows' ORDER BY 1",
            &[],
        )
        .await
        .unwrap()
        .iter()
        .map(|row| (row.get(0), row.get(1), row.get(2)))
        .collect();
    assert_eq!(
        tables,
        ["desk_alias", "desk_image", "report", "report_version"].map(|table| (
            table.to_owned(),
            true,
            true
        ))
    );
}

#[tokio::test]
async fn another_agent_neither_reads_nor_edits_a_report_and_no_agent_deletes_one_or_its_versions() {
    let database = support::database("brain_reports_own");
    let alpha = connect(&database.app_dsn()).await;
    alpha
        .batch_execute(
            "SET lina.agent_id = 'alpha';
             INSERT INTO reports.report (report_id, agent_id, title, summary)
             VALUES ('rep_000000000001', 'alpha', 'Disk check', 'Two disks are near full.');
             INSERT INTO reports.report_version (report_id, version, agent_id, title, summary, body)
             VALUES ('rep_000000000001', 1, 'alpha', 'Disk check', 'Two disks are near full.', 'Disks.');",
        )
        .await
        .unwrap();

    let beta = connect(&database.app_dsn()).await;
    beta.batch_execute("SET lina.agent_id = 'beta'")
        .await
        .unwrap();
    let seen: i64 = beta
        .query_one(
            "SELECT (SELECT count(*) FROM reports.report) + (SELECT count(*) FROM reports.report_version)",
            &[],
        )
        .await
        .unwrap()
        .get(0);
    assert_eq!(seen, 0);
    assert_eq!(
        beta.execute("UPDATE reports.report SET title = 'Mine now'", &[])
            .await
            .unwrap(),
        0
    );

    for delete in [
        "DELETE FROM reports.report_version WHERE report_id = 'rep_000000000001'",
        "DELETE FROM reports.report WHERE report_id = 'rep_000000000001'",
    ] {
        let refused = alpha.batch_execute(delete).await.unwrap_err();
        assert_eq!(
            refused.code(),
            Some(&SqlState::INSUFFICIENT_PRIVILEGE),
            "{delete}"
        );
    }
}
