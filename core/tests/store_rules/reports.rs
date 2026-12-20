//! The reports' store rules (migrations 0025, 0030): every agent keeps to its own reports, and no version is lost.

use tokio_postgres::error::SqlState;

use crate::*;

#[tokio::test]
async fn another_agent_neither_reads_nor_edits_a_report_and_no_agent_deletes_one_or_its_versions() {
    let db = support::database("brain_reports_own");
    let alpha = agent(&db, "alpha").await;
    exec(&alpha, "INSERT INTO goals.reports (report_id, agent_id, title, summary) VALUES ('rep_000000000001', 'alpha', 'Disk check', 'Two disks are near full.'); INSERT INTO goals.report_versions (report_id, version, agent_id, title, summary, body) VALUES ('rep_000000000001', 1, 'alpha', 'Disk check', 'Two disks are near full.', 'Disks.');").await;
    exec(&alpha, "INSERT INTO goals.report_images VALUES ('rep_000000000001', 1, 0, 'alpha', 'image/png', 'chart')").await;
    let beta = agent(&db, "beta").await;
    let pictures = "SELECT count(*) FROM goals.report_images";
    assert_eq!(count_of(&alpha, pictures, &[]).await, 1);
    assert_eq!(count_of(&beta, pictures, &[]).await, 0);
    assert_eq!(
        count_of(&beta, "SELECT count(*) FROM goals.report_item_images", &[]).await,
        0
    );
    refused! { &beta, SqlState::INSUFFICIENT_PRIVILEGE =>
        "INSERT INTO goals.report_images VALUES ('rep_000000000001', 1, 1, 'beta', 'image/png', 'other')";
    }
    let q = "SELECT (SELECT count(*) FROM goals.reports) + (SELECT count(*) FROM goals.report_versions)";
    check! { count_of(&beta, q, &[]).await => 0; beta.execute("UPDATE goals.reports SET title = 'Mine now'", &[]).await.unwrap() => 0; }
    refused! { &alpha, SqlState::INSUFFICIENT_PRIVILEGE =>
        "DELETE FROM goals.report_images WHERE report_id = 'rep_000000000001'";
        "DELETE FROM goals.report_versions WHERE report_id = 'rep_000000000001'";
        "DELETE FROM goals.reports WHERE report_id = 'rep_000000000001'";
    }
}
