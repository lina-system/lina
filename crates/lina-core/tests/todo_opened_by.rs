//! Who opened a to-do is its own mark, `opened_by` (lina#1690): the migration sets it for the rows that exist from
//! what only the person's own to-do lacks, a reason and a once_key.

mod support;

use lina_core::store::{AgentId, Store};
use lina_core::work::{self, NewTodo, OpenedBy};

#[tokio::test]
async fn the_migration_marks_the_to_dos_an_agent_or_the_core_opened() {
    let database = support::database("todo_opened_by_migration");
    database.lina_core(&["agent", "set", "alpha", "--model", "test-model"]);
    let store = Store::connect(&database.app_dsn(), 1).await.unwrap();
    store
        .shared(async |transaction| {
            let keeper = AgentId::new("alpha");
            for (what, why, once_key) in [
                ("persons", "", None),
                ("agents", "The plan waits on it.", None),
                ("cores", "", Some("drive:ask")),
            ] {
                let new = NewTodo {
                    goal: None,
                    task: None,
                    what,
                    why,
                    recommend: "",
                    material: "",
                    once_key,
                    options: &[],
                    due: None,
                    judgement: false,
                    held: false,
                    opened_by: OpenedBy::Person,
                };
                work::todo_open(transaction, &keeper, new).await?;
            }
            Ok(())
        })
        .await
        .unwrap();
    let (owner, connection) = tokio_postgres::connect(&database.owner_dsn(), tokio_postgres::NoTls)
        .await
        .unwrap();
    tokio::spawn(connection);
    // The database was made already migrated, so the column goes before the file runs again over the rows.
    // memory.search reads opened_by, so the function goes first. 0122 does not put it back.
    owner
        .batch_execute(
            "DROP FUNCTION memory.search(text[], vector, text, integer);
             ALTER TABLE work.todos DROP COLUMN opened_by",
        )
        .await
        .unwrap();
    owner
        .batch_execute(include_str!(
            "../../../services/store/migrations/0122_todo_opened_by.sql"
        ))
        .await
        .unwrap();

    let rows = owner
        .query("SELECT what, opened_by FROM work.todos ORDER BY what", &[])
        .await
        .unwrap();
    let marks: Vec<(String, String)> = rows.iter().map(|row| (row.get(0), row.get(1))).collect();
    let expected = [
        ("agents", "agent"),
        ("cores", "agent"),
        ("persons", "person"),
    ];
    assert_eq!(
        marks,
        expected.map(|(what, mark)| (what.to_owned(), mark.to_owned()))
    );
}
