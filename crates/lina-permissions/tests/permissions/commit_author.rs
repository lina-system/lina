// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
use lina_permissions::sdk::*;

const BOT: &str = "1+example-app[bot]@users.noreply.github.com";

fn repository(id: &str) -> RepositoryId {
    RepositoryId::new(id).unwrap()
}

fn commit(id: &str, name: &str, email: &str) -> Commit {
    Commit {
        id: id.into(),
        author_name: name.into(),
        author_email: email.into(),
    }
}

fn bot() -> WorkerBot {
    WorkerBot { email: BOT.into() }
}

#[test]
fn the_check_is_off_until_the_owner_turns_it_on_for_a_repository() {
    let (site, tools) = (repository("site"), repository("tools"));
    let by_owner = [commit("a1", "Owner", "owner@example.com")];
    let mut authors = CommitAuthors::default();
    assert_eq!(authors.check_push(&site, "Lina", &by_owner), Ok(()));

    let agent = Asker::Agent(AgentId::new("lina").unwrap());
    for by in [agent, Asker::Outside] {
        assert_eq!(
            authors.turn_on(&by, site.clone(), bot()),
            Err(GrantError::NotOwner)
        );
    }
    authors
        .turn_on(&Asker::OwnerCard, site.clone(), bot())
        .unwrap();
    assert!(authors.check_push(&site, "Lina", &by_owner).is_err());
    assert_eq!(authors.check_push(&tools, "Lina", &by_owner), Ok(()));
    assert_eq!(
        authors.turn_off(&Asker::Outside, &site),
        Err(GrantError::NotOwner)
    );
}

#[test]
fn one_commit_of_another_author_refuses_the_push_and_names_both() {
    let site = repository("site");
    let mut authors = CommitAuthors::default();
    authors
        .turn_on(&Asker::OwnerCard, site.clone(), bot())
        .unwrap();
    let good = commit("a1", "Lina", BOT);
    assert_eq!(
        authors.check_push(&site, "Lina", std::slice::from_ref(&good)),
        Ok(())
    );

    for wrong in [
        commit("b2", "Owner", "owner@example.com"),
        commit("b2", "Lina", "owner@example.com"),
        commit("b2", "Nova\nok", BOT),
    ] {
        let push = [good.clone(), wrong.clone(), good.clone()];
        let refusal = authors.check_push(&site, "Lina", &push).unwrap_err();
        assert_eq!(refusal.commit, wrong);
        let line = refusal.to_string();
        assert_eq!(line.lines().count(), 1);
        for part in ["Lina", BOT, wrong.author_email.as_str()] {
            assert!(line.contains(part), "{line}");
        }
    }
}
