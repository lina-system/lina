//! The page finder (migration 0191): one function finds the page for a name, by identifying code, folded title and
//! alias, and a trigger refuses a second page for the same thing.

use tokio_postgres::Client;

use crate::{agent, connect, support};

const SLUG: &str = "organization:Samsung Electronics (krx:005930)";

/// `brain.page_for` as an organization, for the shared pages.
async fn page_for(client: &Client, name: &str, codes: &[&str], make: bool) -> Option<String> {
    let codes: Vec<String> = codes.iter().map(|code| (*code).to_owned()).collect();
    client
        .query_one(
            "SELECT brain.page_for('organization', $1, $2::text[], false, $3)",
            &[&name, &codes, &make],
        )
        .await
        .unwrap()
        .get(0)
}

async fn count(owner: &Client) -> i64 {
    owner
        .query_one("SELECT count(*) FROM brain.pages", &[])
        .await
        .unwrap()
        .get(0)
}

/// An insert of a rows-only organization page, and the message it is refused with.
async fn refused(owner: &Client, slug: &str, title: &str, codes: &[&str]) -> String {
    let codes: Vec<String> = codes.iter().map(|code| (*code).to_owned()).collect();
    owner
        .execute(
            "INSERT INTO brain.pages (slug, type, title, compiled_truth, codes)
             VALUES ($1, 'organization', $2, '', $3::text[])",
            &[&slug, &title, &codes],
        )
        .await
        .unwrap_err()
        .as_db_error()
        .unwrap()
        .message()
        .to_owned()
}

/// A company by its two names and its listing code is one page, and its two other names are aliases.
#[tokio::test]
async fn three_names_for_one_company_land_on_one_page() {
    let database = support::database("page_three_names");
    let alpha = agent(&database, "alpha").await;
    let owner = connect(&database.owner_dsn()).await;

    let page = page_for(&alpha, "Samsung Electronics", &["krx:005930"], true).await;
    assert_eq!(page.as_deref(), Some(SLUG));
    for name in ["삼성전자", "005930"] {
        assert_eq!(
            page_for(&alpha, name, &["KRX:005930"], false)
                .await
                .as_deref(),
            Some(SLUG)
        );
    }
    let aliases: Vec<(String, String, String)> = owner
        .query(
            "SELECT alias, slug, origin FROM brain.aliases ORDER BY alias COLLATE \"C\"",
            &[],
        )
        .await
        .unwrap()
        .iter()
        .map(|row| (row.get(0), row.get(1), row.get(2)))
        .collect();
    let name = |alias: &str| (alias.to_owned(), SLUG.to_owned(), "name".to_owned());
    assert_eq!(aliases, [name("005930"), name("삼성전자")]);
    assert_eq!(
        page_for(&alpha, "삼성전자", &[], false).await.as_deref(),
        Some(SLUG)
    );
    assert_eq!(count(&owner).await, 1);
}

/// A page whose folded title, alias or code already names a page of its type is refused, naming that page.
#[tokio::test]
async fn a_second_page_for_the_same_thing_is_refused() {
    let database = support::database("page_second");
    let alpha = agent(&database, "alpha").await;
    let owner = connect(&database.owner_dsn()).await;
    page_for(&alpha, "Samsung Electronics", &["krx:005930"], true).await;
    page_for(&alpha, "삼성전자", &["krx:005930"], false).await;

    for (title, codes) in [
        ("  samsung   ELECTRONICS", &[][..]),
        ("삼성전자", &[][..]),
        ("Another name", &["krx:005930"][..]),
    ] {
        let message = refused(&owner, "organization:second", title, codes).await;
        assert!(message.contains(SLUG), "{message}");
    }
    assert_eq!(count(&owner).await, 1);
}

/// Two codes that differ never join two pages, even when the names agree.
#[tokio::test]
async fn two_codes_that_differ_never_join_two_pages() {
    let database = support::database("page_codes_differ");
    let alpha = agent(&database, "alpha").await;
    let owner = connect(&database.owner_dsn()).await;

    let first = page_for(&alpha, "Hanwha", &["krx:000880"], true)
        .await
        .unwrap();
    let second = page_for(&alpha, "Hanwha", &["krx:009830"], true)
        .await
        .unwrap();
    assert_ne!(first, second);
    assert_eq!(
        page_for(&alpha, "Hanwha", &["krx:000880"], false).await,
        Some(first.clone())
    );
    assert_eq!(
        page_for(&alpha, "Hanwha", &["krx:009830"], false).await,
        Some(second.clone())
    );
    let codes: Vec<(String, Vec<String>)> = owner
        .query("SELECT slug, codes FROM brain.pages ORDER BY slug", &[])
        .await
        .unwrap()
        .iter()
        .map(|row| (row.get(0), row.get(1)))
        .collect();
    assert_eq!(
        codes,
        [
            (first, vec!["krx:000880".to_owned()]),
            (second, vec!["krx:009830".to_owned()]),
        ]
    );
    assert_eq!(page_for(&alpha, "Hanwha", &[], false).await, None);
    assert_eq!(page_for(&alpha, "Hanwha", &[], true).await, None);
    assert_eq!(count(&owner).await, 2);
}

/// An alias the Python import wrote is found by its own text, whatever key Python folded it to.
#[tokio::test]
async fn an_imported_alias_names_its_page() {
    let database = support::database("page_imported_alias");
    let alpha = agent(&database, "alpha").await;
    let owner = connect(&database.owner_dsn()).await;
    owner
        .batch_execute(
            "INSERT INTO brain.pages (slug, path, type, title, compiled_truth)
                 VALUES ('street-works', 'street-works.md', 'organization', 'Street Works', '');
             INSERT INTO brain.aliases (alias_key, slug, alias, origin)
                 VALUES ('strasse', 'street-works', 'Straße', 'frontmatter');",
        )
        .await
        .unwrap();

    assert_eq!(
        page_for(&alpha, "STRAßE", &[], false).await.as_deref(),
        Some("street-works")
    );
    let message = refused(&owner, "organization:second", "straße", &[]).await;
    assert!(message.contains("street-works"), "{message}");
}

/// The person's page is found by the person alone: a person file titled `owner` stays the file's, and the person
/// refiner's page is still made.
#[tokio::test]
async fn a_page_titled_as_the_person_is_not_the_persons() {
    let database = support::database("page_person_title");
    let alpha = agent(&database, "alpha").await;
    let owner = connect(&database.owner_dsn()).await;
    owner
        .execute(
            "INSERT INTO brain.pages (slug, path, type, title, compiled_truth)
             VALUES ('owner', 'owner.md', 'person', 'Owner', '')",
            &[],
        )
        .await
        .unwrap();

    let page: Option<String> = alpha
        .query_one("SELECT brain.person_page('owner', false)", &[])
        .await
        .unwrap()
        .get(0);
    assert_eq!(page.as_deref(), Some("person:owner"));
    assert_eq!(count(&owner).await, 2);
}

/// A page holds one code of each scheme: a writer that gives it a second is refused, and two lookups at once with two
/// codes of one scheme give the page one of them; the other finds no page.
#[tokio::test]
async fn one_page_never_holds_two_codes_of_one_scheme() {
    let database = support::database("page_one_code_per_scheme");
    let alpha = agent(&database, "alpha").await;
    let beta = agent(&database, "beta").await;
    let owner = connect(&database.owner_dsn()).await;
    let page = page_for(&alpha, "Hanwha", &[], true).await.unwrap();

    alpha.batch_execute("BEGIN").await.unwrap();
    assert_eq!(
        page_for(&alpha, "Hanwha", &["krx:000880"], false).await,
        Some(page.clone())
    );
    let other =
        tokio::spawn(async move { page_for(&beta, "Hanwha", &["krx:009830"], false).await });
    tokio::time::sleep(std::time::Duration::from_millis(300)).await;
    alpha.batch_execute("COMMIT").await.unwrap();
    assert_eq!(other.await.unwrap(), None);
    let codes: Vec<String> = owner
        .query_one("SELECT codes FROM brain.pages WHERE slug = $1", &[&page])
        .await
        .unwrap()
        .get(0);
    assert_eq!(codes, ["krx:000880"]);

    let error = owner
        .execute(
            "UPDATE brain.pages SET codes = codes || 'KRX:009830'::text WHERE slug = $1",
            &[&page],
        )
        .await
        .unwrap_err();
    assert!(
        error
            .as_db_error()
            .unwrap()
            .message()
            .contains("two krx codes"),
        "{error}"
    );
}
