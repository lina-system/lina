// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
use std::cell::Cell;
use std::time::SystemTime;

use lina_vault::sdk::*;

const AT: SystemTime = SystemTime::UNIX_EPOCH;
const VALUES: [&str; 3] = ["mina-account-name", "hunter2-password", "918273"];

/// A password manager that counts how often it is asked.
#[derive(Default)]
struct Manager {
    reads: Cell<u32>,
    locked: bool,
}

impl Source for Manager {
    fn read(&self, _: &PersonId, _: &CredentialId) -> Result<SignInValues, SourceUnavailable> {
        self.reads.set(self.reads.get() + 1);
        if self.locked {
            return Err(SourceUnavailable);
        }
        let [account, password, code] = VALUES.map(|value| Secret::new(value.to_owned()));
        Ok(SignInValues {
            account,
            password,
            one_time_code: Some(code),
        })
    }
}

/// A page that shows each address in turn and stays at the last one.
struct Page {
    sites: Vec<Option<Site>>,
    looked: Cell<usize>,
    refuses: bool,
    typed: Vec<String>,
}

impl Page {
    fn at(origins: &[&str]) -> Self {
        Self {
            sites: origins
                .iter()
                .map(|origin| Site::new(origin).ok())
                .collect(),
            looked: Cell::new(0),
            refuses: false,
            typed: Vec::new(),
        }
    }
}

impl SignInForm for Page {
    fn site(&self) -> Option<Site> {
        let now = self.looked.replace(self.looked.get() + 1);
        self.sites[now.min(self.sites.len() - 1)].clone()
    }

    fn fill(&mut self, values: &SignInValues) -> Result<(), FillFailed> {
        if self.refuses {
            return Err(FillFailed);
        }
        let code = values.one_time_code.as_ref();
        for value in [Some(&values.account), Some(&values.password), code] {
            self.typed
                .extend(value.map(|value| value.expose().to_owned()));
        }
        Ok(())
    }
}

const SHOP: &str = "https://login.shop.example";

fn person(id: &str) -> PersonId {
    PersonId::new(id).unwrap()
}

fn mina() -> Asker {
    Asker::Person(person("mina"))
}

fn grant_id(id: &str) -> GrantId {
    GrantId::new(id).unwrap()
}

fn shop() -> CredentialId {
    CredentialId::new("shop").unwrap()
}

fn scope() -> SignInScope {
    SignInScope {
        credential: shop(),
        agent: AgentId::new("lina").unwrap(),
        task: TaskId::new("order").unwrap(),
        site: Site::new(SHOP).unwrap(),
    }
}

fn attempt() -> SignInAttempt {
    SignInAttempt {
        holder: person("mina"),
        grant: grant_id("g1"),
        agent: AgentId::new("lina").unwrap(),
        task: TaskId::new("order").unwrap(),
    }
}

/// Mina's shop account, which Lina may use for the order.
fn vault() -> Vault {
    let mut vault = Vault::default();
    vault
        .add(AT, &mina(), shop(), Site::new(SHOP).unwrap())
        .unwrap();
    vault.grant(AT, &mina(), grant_id("g1"), scope()).unwrap();
    vault
}

fn events(vault: &Vault) -> Vec<AuditEvent> {
    let entries = vault.audit_of(&person("mina"));
    entries.iter().map(|entry| entry.event.clone()).collect()
}

/// Tries `attempt` and checks that it stops with `why` before the password manager is asked.
#[track_caller]
fn refused(vault: &mut Vault, attempt: &SignInAttempt, page: &mut Page, why: VaultError) {
    let manager = Manager::default();
    assert_eq!(vault.sign_in(AT, attempt, &manager, page), Err(why));
    assert_eq!((manager.reads.get(), page.typed.len()), (0, 0));
    let last = events(vault).pop().unwrap();
    assert_eq!(last, AuditEvent::Refused(attempt.grant.clone(), why));
}

#[test]
fn a_sign_in_fills_the_form_and_shows_no_value_anywhere_else() {
    let mut vault = vault();
    let mut page = Page::at(&[SHOP]);
    let answer = vault.sign_in(AT, &attempt(), &Manager::default(), &mut page);
    assert_eq!(answer, Ok(()));
    assert_eq!(page.typed, VALUES);

    let person = person("mina");
    let handles: Vec<_> = vault.credentials_of(&person).collect();
    let shown = format!("{vault:?} {handles:?} {:?}", vault.audit_of(&person));
    for value in VALUES {
        assert!(!shown.contains(value), "{value}");
    }
    let id = grant_id("g1");
    assert_eq!(
        events(&vault),
        [
            AuditEvent::Added,
            AuditEvent::Granted(id.clone()),
            AuditEvent::Read(id.clone()),
            AuditEvent::Filled(id),
        ]
    );
}

#[test]
fn a_grant_covers_one_agent_in_one_task() {
    let mut vault = vault();
    let other_agent = SignInAttempt {
        agent: AgentId::new("nova").unwrap(),
        ..attempt()
    };
    let other_task = SignInAttempt {
        task: TaskId::new("next").unwrap(),
        ..attempt()
    };
    for attempt in [other_agent, other_task] {
        refused(
            &mut vault,
            &attempt,
            &mut Page::at(&[SHOP]),
            VaultError::NotGranted,
        );
    }
}

#[test]
fn a_page_at_another_address_gets_no_value() {
    let mut vault = vault();
    for look_alike in [
        "https://shop.example",
        "https://login.shop.example.evil.test",
        "https://login-shop.example",
        "https://login.shop.example:8443",
        "http://login.shop.example",
    ] {
        refused(
            &mut vault,
            &attempt(),
            &mut Page::at(&[look_alike]),
            VaultError::WrongSite,
        );
    }
}

#[test]
fn a_page_that_moves_while_the_source_is_asked_gets_no_value() {
    let mut vault = vault();
    let mut page = Page::at(&[SHOP, "https://evil.test"]);
    assert_eq!(
        vault.sign_in(AT, &attempt(), &Manager::default(), &mut page),
        Err(VaultError::WrongSite)
    );
    assert!(page.typed.is_empty());
    let id = grant_id("g1");
    assert_eq!(
        events(&vault)[2..],
        [
            AuditEvent::Read(id.clone()),
            AuditEvent::Stopped(id, VaultError::WrongSite)
        ]
    );
}

#[test]
fn a_failed_sign_in_is_recorded_too() {
    let locked = Manager {
        locked: true,
        ..Manager::default()
    };
    let mut refusing = Page::at(&[SHOP]);
    refusing.refuses = true;
    for (manager, mut page, why) in [
        (locked, Page::at(&[SHOP]), VaultError::SourceUnavailable),
        (Manager::default(), refusing, VaultError::FillFailed),
    ] {
        let mut vault = vault();
        assert_eq!(vault.sign_in(AT, &attempt(), &manager, &mut page), Err(why));
        assert_eq!(
            events(&vault).pop(),
            Some(AuditEvent::Stopped(grant_id("g1"), why))
        );
    }
}

#[test]
fn a_withdrawn_or_finished_grant_stays_closed() {
    let id = grant_id("g1");
    let mut withdrawn = vault();
    withdrawn.withdraw(AT, &mina(), &id).unwrap();
    let mut finished = vault();
    finished.end_task(AT, &scope().task);
    for (mut vault, event) in [
        (withdrawn, AuditEvent::GrantWithdrawn(id.clone())),
        (finished, AuditEvent::GrantEnded(id.clone())),
    ] {
        assert_eq!(events(&vault).pop(), Some(event));
        refused(
            &mut vault,
            &attempt(),
            &mut Page::at(&[SHOP]),
            VaultError::NotGranted,
        );
        assert_eq!(
            vault.grant(AT, &mina(), id.clone(), scope()),
            Err(VaultError::Taken)
        );
    }
}

#[test]
fn a_retired_credential_never_comes_back() {
    let mut vault = vault();
    vault.retire(AT, &mina(), &shop()).unwrap();
    refused(
        &mut vault,
        &attempt(),
        &mut Page::at(&[SHOP]),
        VaultError::NotGranted,
    );
    assert_eq!(
        vault.grant(AT, &mina(), grant_id("g2"), scope()),
        Err(VaultError::Retired)
    );
    assert_eq!(
        vault.add(AT, &mina(), shop(), Site::new(SHOP).unwrap()),
        Err(VaultError::Taken)
    );
}

#[test]
fn an_agent_cannot_manage_the_vault() {
    let mut vault = vault();
    let lina = Asker::Agent(AgentId::new("lina").unwrap());
    let site = Site::new(SHOP).unwrap();
    let new = CredentialId::new("new").unwrap();
    let denied = Err(VaultError::NotAPerson);
    assert_eq!(vault.add(AT, &lina, new, site), denied);
    assert_eq!(vault.grant(AT, &lina, grant_id("g2"), scope()), denied);
    assert_eq!(vault.withdraw(AT, &lina, &grant_id("g1")), denied);
    assert_eq!(vault.retire(AT, &lina, &shop()), denied);
}

#[test]
fn a_grant_is_only_for_the_site_of_the_credential() {
    let mut vault = vault();
    let elsewhere = SignInScope {
        site: Site::new("https://evil.test").unwrap(),
        ..scope()
    };
    assert_eq!(
        vault.grant(AT, &mina(), grant_id("g2"), elsewhere),
        Err(VaultError::WrongSite)
    );
}

#[test]
fn two_people_with_the_same_names_stay_apart() {
    let mut vault = vault();
    let (jude, shop_site) = (Asker::Person(person("jude")), Site::new(SHOP).unwrap());
    // Mina's credential and grant look to Jude as if there were none.
    assert_eq!(
        vault.grant(AT, &jude, grant_id("g1"), scope()),
        Err(VaultError::NoSuchCredential)
    );
    assert_eq!(
        vault.retire(AT, &jude, &shop()),
        Err(VaultError::NoSuchCredential)
    );
    assert_eq!(
        vault.withdraw(AT, &jude, &grant_id("g1")),
        Err(VaultError::NoSuchGrant)
    );
    assert_eq!(vault.credentials_of(&person("jude")).count(), 0);
    assert_eq!(vault.audit_of(&person("jude")), []);

    let before = events(&vault);
    vault.add(AT, &jude, shop(), shop_site).unwrap();
    vault.grant(AT, &jude, grant_id("g1"), scope()).unwrap();
    vault.retire(AT, &jude, &shop()).unwrap();
    assert_eq!(events(&vault), before);
    assert_eq!(vault.audit_of(&person("jude"))[0].number, 1);
    let mut page = Page::at(&[SHOP]);
    let answer = vault.sign_in(AT, &attempt(), &Manager::default(), &mut page);
    assert_eq!(answer, Ok(()), "Mina's grant is untouched");
}

#[test]
fn records_are_only_added() {
    let mut vault = vault();
    let mut seen = vault.audit_of(&person("mina")).to_vec();
    let steps: [fn(&mut Vault); 4] = [
        |v| {
            let _ = v.sign_in(
                AT,
                &attempt(),
                &Manager::default(),
                &mut Page::at(&["https://evil.test"]),
            );
        },
        |v| v.withdraw(AT, &mina(), &grant_id("g1")).unwrap(),
        |v| v.grant(AT, &mina(), grant_id("g2"), scope()).unwrap(),
        |v| v.retire(AT, &mina(), &shop()).unwrap(),
    ];
    for step in steps {
        step(&mut vault);
        let now = vault.audit_of(&person("mina"));
        assert!(now.len() > seen.len());
        assert_eq!(now[..seen.len()], seen);
        assert!(now.iter().map(|entry| entry.number).eq(1..=now.len()));
        seen = now.to_vec();
    }
}

#[test]
fn a_site_is_a_whole_https_origin() {
    let same = [
        "HTTPS://Login.Shop.Example",
        "https://login.shop.example:443",
    ];
    for origin in same {
        assert_eq!(Site::new(origin), Site::new(SHOP));
    }
    for origin in [
        "http://shop.example",
        "https://",
        "https://shop.example/",
        "https://shop.example/login",
        "https://shop.example@evil.test",
        "https://shop..example",
        "https://shop.example:",
        "https://shop.example:99999",
        "https://shöp.example",
        "https://shop.example\n",
    ] {
        assert_eq!(Site::new(origin), Err(InvalidSite), "{origin:?}");
    }
}
