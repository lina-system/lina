//! The reports' store rules (migrations 0025, 0030): every agent keeps to its own reports, and no version is lost.

use tokio_postgres::error::SqlState;

use crate::*;

#[tokio::test]
async fn migration_0025_runs_again_and_every_reports_table_forces_the_agent_row_policy() {
    let (_db, o) = open_owner("brain_reports_rls").await;
    exec(
        &o,
        include_str!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../services/store/migrations/0025_report.sql"
        )),
    )
    .await;
    let q = "SELECT c.relname, c.relrowsecurity, c.relforcerowsecurity FROM pg_policy p JOIN pg_class c ON c.oid = p.polrelid JOIN pg_namespace n ON n.oid = c.relnamespace WHERE n.nspname = 'reports' AND p.polname = 'lina_agent_rows' ORDER BY 1";
    check! { q3::<String, bool, bool>(&o, q, &[]).await => ["desk_alias", "desk_image", "report", "report_version"].map(|t| (t.to_owned(), true, true)); }
}

#[tokio::test]
async fn another_agent_neither_reads_nor_edits_a_report_and_no_agent_deletes_one_or_its_versions() {
    let db = support::database("brain_reports_own");
    let alpha = agent(&db, "alpha").await;
    exec(&alpha, "INSERT INTO reports.report (report_id, agent_id, title, summary) VALUES ('rep_000000000001', 'alpha', 'Disk check', 'Two disks are near full.'); INSERT INTO reports.report_version (report_id, version, agent_id, title, summary, body) VALUES ('rep_000000000001', 1, 'alpha', 'Disk check', 'Two disks are near full.', 'Disks.');").await;
    let beta = agent(&db, "beta").await;
    let q = "SELECT (SELECT count(*) FROM reports.report) + (SELECT count(*) FROM reports.report_version)";
    check! { count_of(&beta, q, &[]).await => 0; beta.execute("UPDATE reports.report SET title = 'Mine now'", &[]).await.unwrap() => 0; }
    refused! { &alpha, SqlState::INSUFFICIENT_PRIVILEGE =>
        "DELETE FROM reports.report_version WHERE report_id = 'rep_000000000001'";
        "DELETE FROM reports.report WHERE report_id = 'rep_000000000001'";
    }
}
