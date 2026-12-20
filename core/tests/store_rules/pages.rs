//! The page finder (migration 0191): one function finds the page for a name, by identifying code, folded title and
//! alias, and a trigger refuses a second page for the same thing.

use tokio_postgres::Client;

use crate::*;

const SLUG: &str = "organization:Samsung Electronics (krx:005930)";

async fn page_for(client: &Client, name: &str, codes: &[&str], make: bool) -> Option<String> {
    let codes: Vec<String> = codes.iter().map(|c| (*c).to_owned()).collect();
    one(
        client,
        "SELECT memory.page_for('organization', $1, $2::text[], false, $3)",
        &[&name, &codes, &make],
    )
    .await
}

async fn count(owner: &Client) -> i64 {
    count_of(owner, "SELECT count(*) FROM memory.pages", &[]).await
}

async fn refused_page(owner: &Client, slug: &str, title: &str, codes: &[&str]) -> String {
    let codes: Vec<String> = codes.iter().map(|c| (*c).to_owned()).collect();
    let sql = "INSERT INTO memory.pages (slug, type, title, compiled_truth, codes) VALUES ($1, 'organization', $2, '', $3::text[])";
    owner
        .execute(sql, &[&slug, &title, &codes])
        .await
        .unwrap_err()
        .as_db_error()
        .unwrap()
        .message()
        .to_owned()
}

#[tokio::test]
async fn three_names_for_one_company_land_on_one_page() {
    let (db, owner) = open_owner("page_three_names").await;
    let alpha = agent(&db, "alpha").await;
    check! { page_for(&alpha, "Samsung Electronics", &["krx:005930"], true).await.as_deref() => Some(SLUG); }
    table! { |n| { assert_eq!(page_for(&alpha, n, &["KRX:005930"], false).await.as_deref(), Some(SLUG)); }; "삼성전자"; "005930"; }
    let name = |a: &str| (a.to_owned(), SLUG.to_owned(), "name".to_owned());
    check! {
        q3::<String, String, String>(&owner, "SELECT alias, slug, origin FROM memory.aliases ORDER BY alias COLLATE \"C\"", &[]).await => [name("005930"), name("삼성전자")];
        page_for(&alpha, "삼성전자", &[], false).await.as_deref() => Some(SLUG);
        count(&owner).await => 1;
    }
}

#[tokio::test]
async fn a_second_page_for_the_same_thing_is_refused() {
    let (db, owner) = open_owner("page_second").await;
    let alpha = agent(&db, "alpha").await;
    seq! { page_for(&alpha, "Samsung Electronics", &["krx:005930"], true).await; page_for(&alpha, "삼성전자", &["krx:005930"], false).await; }
    table! { |(title, codes)| { let m = refused_page(&owner, "organization:second", title, codes).await; assert!(m.contains(SLUG), "{m}"); };
        ("  samsung   ELECTRONICS", &[][..]); ("삼성전자", &[][..]); ("Another name", &["krx:005930"][..]);
    }
    check! { count(&owner).await => 1; }
}

#[tokio::test]
async fn two_codes_that_differ_never_join_two_pages() {
    let (db, owner) = open_owner("page_codes_differ").await;
    let alpha = agent(&db, "alpha").await;
    let first = page_for(&alpha, "Hanwha", &["krx:000880"], true)
        .await
        .unwrap();
    let second = page_for(&alpha, "Hanwha", &["krx:009830"], true)
        .await
        .unwrap();
    assert_ne!(first, second);
    check! {
        page_for(&alpha, "Hanwha", &["krx:000880"], false).await => Some(first.clone());
        page_for(&alpha, "Hanwha", &["krx:009830"], false).await => Some(second.clone());
        q2::<String, Vec<String>>(&owner, "SELECT slug, codes FROM memory.pages ORDER BY slug", &[]).await => [(first, vec!["krx:000880".to_owned()]), (second, vec!["krx:009830".to_owned()])];
        page_for(&alpha, "Hanwha", &[], false).await => None;
        page_for(&alpha, "Hanwha", &[], true).await => None;
        count(&owner).await => 2;
    }
}

#[tokio::test]
async fn an_imported_alias_names_its_page() {
    let (db, owner) = open_owner("page_imported_alias").await;
    let alpha = agent(&db, "alpha").await;
    exec(&owner, "INSERT INTO memory.pages (slug, path, type, title, compiled_truth) VALUES ('street-works', 'street-works.md', 'organization', 'Street Works', ''); INSERT INTO memory.aliases (alias_key, slug, alias, origin) VALUES ('strasse', 'street-works', 'Straße', 'frontmatter');").await;
    let msg = refused_page(&owner, "organization:second", "straße", &[]).await;
    check! { page_for(&alpha, "STRAßE", &[], false).await.as_deref() => Some("street-works"); msg.contains("street-works") => true; }
}

#[tokio::test]
async fn agent_pages_use_the_exact_id_in_both_views() {
    let write =
        "SELECT memory.add_line(memory.page_of($1, $2), NULL, current_date, $3, ARRAY[$4::bigint])";
    let search =
        "SELECT l.page_slug, l.line_id, l.text FROM memory.search(ARRAY[$1], NULL, NULL, 50) AS hit
        JOIN memory.lines AS l ON hit.ref = 'line:' || l.line_id";
    let lower = ("agent:b", "repairs", "workshop");
    let upper = ("agent:B", "laundry", "tailoring");
    for (name, order) in [
        ("lower_first", [lower, upper]),
        ("upper_first", [upper, lower]),
    ] {
        let (db, owner) = open_owner(name).await;
        let a = agent(&db, "a").await;
        let c = agent(&db, "c").await;
        let source: i64 = one(&owner, "INSERT INTO talk.messages (uid, source, agent_id, role, speaker, scope, content, content_sha256)
            VALUES ('a:jobs', 'agent', 'a', 'user', 'owner', 'agent', 'b handles repairs in the workshop. B handles laundry and tailoring.', 'x') RETURNING message_id", &[]).await;
        let mut saved = Vec::new();
        for own in [false, true] {
            for (subject, shared, private) in order {
                let text = if own { private } else { shared };
                let id: i64 = one(&a, write, &[&subject, &own, &text, &source]).await;
                saved.push((subject, own, text, id));
            }
        }
        for (subject, own, text, id) in saved {
            assert_eq!(
                one::<Option<i64>>(&a, write, &[&subject, &own, &text, &source]).await,
                None
            );
            let slug = if own {
                format!("{subject}@a")
            } else {
                subject.to_owned()
            };
            let hits = q3::<String, i64, String>(&a, search, &[&text]).await;
            assert_eq!(hits, [(slug, id, text.to_owned())]);
            let other = q3::<String, i64, String>(&c, search, &[&text]).await;
            assert_eq!(other, if own { vec![] } else { hits });
        }
        assert_eq!(count(&owner).await, 4);
        assert_eq!(count(&c).await, 2);
    }
}

#[tokio::test]
async fn a_page_titled_as_the_person_is_not_the_persons() {
    let (db, owner) = open_owner("page_person_title").await;
    let alpha = agent(&db, "alpha").await;
    exec(&owner, "INSERT INTO memory.pages (slug, path, type, title, compiled_truth) VALUES ('owner', 'owner.md', 'person', 'Owner', '')").await;
    check! {
        one::<Option<String>>(&alpha, "SELECT memory.page_of('person:owner', false)", &[]).await.as_deref() => Some("person:owner");
        count(&owner).await => 2;
    }
}

#[tokio::test]
async fn one_page_never_holds_two_codes_of_one_scheme() {
    let (db, owner) = open_owner("page_one_code_per_scheme").await;
    let (alpha, beta) = (agent(&db, "alpha").await, agent(&db, "beta").await);
    let page = page_for(&alpha, "Hanwha", &[], true).await.unwrap();
    exec(&alpha, "BEGIN").await;
    assert_eq!(
        page_for(&alpha, "Hanwha", &["krx:000880"], false).await,
        Some(page.clone())
    );
    let other =
        tokio::spawn(async move { page_for(&beta, "Hanwha", &["krx:009830"], false).await });
    seq! { tokio::time::sleep(std::time::Duration::from_millis(300)).await; exec(&alpha, "COMMIT").await; }
    check! {
        other.await.unwrap() => None;
        one::<Vec<String>>(&owner, "SELECT codes FROM memory.pages WHERE slug = $1", &[&page]).await => ["krx:000880"];
    }
    let err = owner
        .execute(
            "UPDATE memory.pages SET codes = codes || 'KRX:009830'::text WHERE slug = $1",
            &[&page],
        )
        .await
        .unwrap_err();
    assert!(
        err.as_db_error()
            .unwrap()
            .message()
            .contains("two krx codes"),
        "{err}"
    );
}
