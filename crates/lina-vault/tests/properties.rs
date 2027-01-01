// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
//! Random histories and addresses, the same for every run of a seed. Each history is checked
//! against a model that keeps flat lists and reads all of them for every question.

use std::cell::{Cell, RefCell};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::time::{Duration, SystemTime};

use lina_vault::sdk::*;

const CASES: u64 = 2_000;
const STEPS: u64 = 60;
/// Part of every value, and of nothing else.
const MARK: &str = "s3cr3t";

/// SplitMix64. A failing case names its seed.
struct Random(u64);

impl Random {
    fn below(&mut self, limit: usize) -> usize {
        self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut word = self.0;
        word = (word ^ (word >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        word = (word ^ (word >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        ((word ^ (word >> 31)) % limit as u64) as usize
    }

    fn chance(&mut self, one_in: usize) -> bool {
        self.below(one_in) == 0
    }

    fn pick<'a, T: ?Sized>(&mut self, all: &[&'a T]) -> &'a T {
        all[self.below(all.len())]
    }
}

const SITES: [&str; 5] = [
    "https://shop.example",
    "https://login.shop.example",
    "https://shop.example:8443",
    "https://shop.example.evil.test",
    "https://xn--shp-sna.example",
];

fn person(random: &mut Random) -> PersonId {
    PersonId::new(random.pick(&["mina", "mina2", "민아"])).unwrap()
}

fn credential(random: &mut Random) -> CredentialId {
    CredentialId::new(random.pick(&["shop", "bank", "mail"])).unwrap()
}

fn grant(random: &mut Random) -> GrantId {
    GrantId::new(random.pick(&["g1", "g2", "g3", "g4", "g5", "g6"])).unwrap()
}

fn agent(random: &mut Random) -> AgentId {
    AgentId::new(random.pick(&["lina", "lina", "nova"])).unwrap()
}

fn task(random: &mut Random) -> TaskId {
    TaskId::new(random.pick(&["goal-1", "goal-1", "goal-10"])).unwrap()
}

fn site(random: &mut Random) -> Site {
    Site::new(random.pick(&SITES)).unwrap()
}

/// Mostly a person. Otherwise someone who may not manage a vault, under a person's name too.
fn asker(random: &mut Random) -> Asker {
    match random.below(12) {
        0 => Asker::Agent(AgentId::new("mina").unwrap()),
        1 => Asker::Core,
        _ => Asker::Person(person(random)),
    }
}

/// Clocks go back, and they stand before 1970 or near the last time there is.
fn clock(random: &mut Random) -> SystemTime {
    let epoch = SystemTime::UNIX_EPOCH;
    let seconds = Duration::from_secs(random.below(1_000) as u64);
    match random.below(3) {
        0 => epoch - seconds,
        1 => epoch + seconds,
        _ => epoch + Duration::from_secs(i64::MAX as u64) - seconds,
    }
}

/// A password manager whose every answer is different.
struct Manager {
    locked: bool,
    asked: RefCell<Vec<(PersonId, CredentialId)>>,
}

impl Source for Manager {
    fn read(
        &self,
        holder: &PersonId,
        credential: &CredentialId,
    ) -> Result<SignInValues, SourceUnavailable> {
        self.asked
            .borrow_mut()
            .push((holder.clone(), credential.clone()));
        if self.locked {
            return Err(SourceUnavailable);
        }
        let value = |part: &str| Secret::new(format!("{MARK} {part} {holder} {credential}"));
        Ok(SignInValues {
            account: value("account"),
            password: value("password"),
            one_time_code: Some(value("code")),
        })
    }
}

/// A page that is at `first` until it is looked at once, and at `then` after that.
struct Page {
    first: Option<Site>,
    then: Option<Site>,
    looked: Cell<bool>,
    refuses: bool,
    typed: Vec<String>,
}

impl SignInForm for Page {
    fn site(&self) -> Option<Site> {
        match self.looked.replace(true) {
            false => self.first.clone(),
            true => self.then.clone(),
        }
    }

    fn fill(&mut self, values: &SignInValues) -> Result<(), FillFailed> {
        if self.refuses {
            return Err(FillFailed);
        }
        self.typed.push(values.password.expose().to_owned());
        Ok(())
    }
}

/// Everything that was ever added, in order and never indexed.
#[derive(Default)]
struct Model {
    credentials: Vec<(PersonId, CredentialId, Site, CredentialState)>,
    grants: Vec<(PersonId, GrantId, SignInScope, GrantState)>,
    records: Vec<(PersonId, SystemTime, CredentialId, Asker, AuditEvent)>,
}

impl Model {
    fn record(
        &mut self,
        of: &PersonId,
        at: SystemTime,
        c: &CredentialId,
        by: &Asker,
        e: AuditEvent,
    ) {
        self.records
            .push((of.clone(), at, c.clone(), by.clone(), e));
    }

    fn holder(by: &Asker) -> Result<PersonId, VaultError> {
        match by {
            Asker::Person(person) => Ok(person.clone()),
            _ => Err(VaultError::NotAPerson),
        }
    }

    fn credential(&self, of: &PersonId, id: &CredentialId) -> Option<usize> {
        self.credentials
            .iter()
            .position(|(holder, known, ..)| holder == of && known == id)
    }

    fn grant(&self, of: &PersonId, id: &GrantId) -> Option<usize> {
        self.grants
            .iter()
            .position(|(holder, known, ..)| holder == of && known == id)
    }

    fn end(
        &mut self,
        at: SystemTime,
        by: &Asker,
        state: GrantState,
        which: impl Fn(&PersonId, &GrantId, &SignInScope) -> bool,
    ) {
        // One act ends a person's grants in the order of their names.
        let mut ending: Vec<usize> = (0..self.grants.len())
            .filter(|n| {
                let (holder, id, scope, now) = &self.grants[*n];
                *now == GrantState::Active && which(holder, id, scope)
            })
            .collect();
        ending.sort_by_key(|n| self.grants[*n].1.clone());
        for n in ending {
            self.grants[n].3 = state;
            let (holder, id, scope, _) = self.grants[n].clone();
            let event = match state {
                GrantState::TaskEnded => AuditEvent::GrantEnded(id),
                _ => AuditEvent::GrantWithdrawn(id),
            };
            self.record(&holder, at, &scope.credential, by, event);
        }
    }

    fn sign_in(
        &mut self,
        at: SystemTime,
        attempt: &SignInAttempt,
        page: &Page,
        locked: bool,
    ) -> Result<(), VaultError> {
        let of = &attempt.holder;
        let n = self
            .grant(of, &attempt.grant)
            .ok_or(VaultError::NoSuchGrant)?;
        let (_, id, scope, state) = self.grants[n].clone();
        let by = Asker::Agent(attempt.agent.clone());
        let here = Some(scope.site.clone());
        let refused = if state != GrantState::Active
            || scope.agent != attempt.agent
            || scope.task != attempt.task
        {
            Some(VaultError::NotGranted)
        } else {
            (page.first != here).then_some(VaultError::WrongSite)
        };
        if let Some(why) = refused {
            let event = AuditEvent::Refused(id, why);
            self.record(of, at, &scope.credential, &by, event);
            return Err(why);
        }
        self.record(of, at, &scope.credential, &by, AuditEvent::Read(id.clone()));
        let result = match (locked, page.then == here, page.refuses) {
            (true, ..) => Err(VaultError::SourceUnavailable),
            (_, false, _) => Err(VaultError::WrongSite),
            (.., true) => Err(VaultError::FillFailed),
            _ => Ok(()),
        };
        let event = match result {
            Ok(()) => AuditEvent::Filled(id),
            Err(why) => AuditEvent::Stopped(id, why),
        };
        self.record(of, at, &scope.credential, &by, event);
        result
    }

    /// Everything a person can see is what the model says, and it holds no value.
    fn check(&self, vault: &Vault, context: &str) {
        for name in ["mina", "mina2", "민아", "nobody"] {
            let who = PersonId::new(name).unwrap();
            let mut credentials: Vec<_> = self.credentials.iter().filter(|c| c.0 == who).collect();
            credentials.sort_by_key(|c| &c.1);
            let seen: Vec<_> = vault.credentials_of(&who).collect();
            assert_eq!(seen.len(), credentials.len(), "{context}");
            for (handle, (holder, id, site, state)) in seen.iter().zip(credentials) {
                assert_eq!(
                    (handle.holder(), handle.id(), handle.site(), handle.state()),
                    (holder, id, site, *state),
                    "{context}"
                );
            }

            let mut grants: Vec<_> = self.grants.iter().filter(|g| g.0 == who).collect();
            grants.sort_by_key(|g| &g.1);
            let seen: Vec<_> = vault
                .grants_of(&who)
                .map(|(id, grant)| (id, grant.scope(), grant.state()))
                .collect();
            let grants: Vec<_> = grants.iter().map(|g| (&g.1, &g.2, g.3)).collect();
            assert_eq!(seen, grants, "{context}");

            let records: Vec<_> = self
                .records
                .iter()
                .filter(|record| record.0 == who)
                .enumerate()
                .map(|(n, (_, at, credential, by, event))| AuditEntry {
                    number: n + 1,
                    at: *at,
                    credential: credential.clone(),
                    by: by.clone(),
                    event: event.clone(),
                })
                .collect();
            assert_eq!(vault.audit_of(&who), records, "{context}");
        }
        assert!(!format!("{vault:?}").contains(MARK), "{context}");
    }
}

#[test]
fn any_history_of_a_vault_agrees_with_a_model_that_reads_every_row() {
    let (mut filled, mut stopped, mut refused) = (0, 0, 0);
    for seed in 0..CASES {
        let random = &mut Random(seed);
        let (mut vault, mut model) = (Vault::default(), Model::default());
        for step in 0..STEPS {
            let at = clock(random);
            let by = asker(random);
            let context = format!("seed {seed}, step {step}");
            let (real, expected) = match random.below(16) {
                0..3 => {
                    let (id, site) = (credential(random), site(random));
                    let expected = Model::holder(&by).and_then(|of| {
                        if model.credential(&of, &id).is_some() {
                            return Err(VaultError::Taken);
                        }
                        model.record(&of, at, &id, &by, AuditEvent::Added);
                        let row = (of, id.clone(), site.clone(), CredentialState::Active);
                        model.credentials.push(row);
                        Ok(())
                    });
                    (vault.add(at, &by, id, site), expected)
                }
                3..7 => {
                    let id = grant(random);
                    let mut scope = SignInScope {
                        credential: credential(random),
                        agent: agent(random),
                        task: task(random),
                        site: site(random),
                    };
                    let known = Model::holder(&by)
                        .ok()
                        .and_then(|of| model.credential(&of, &scope.credential));
                    // Mostly the right site. A wrong one is left in now and then.
                    if let Some(n) = known.filter(|_| !random.chance(6)) {
                        scope.site = model.credentials[n].2.clone();
                    }
                    let expected = Model::holder(&by).and_then(|of| {
                        let n = known.ok_or(VaultError::NoSuchCredential)?;
                        let (_, _, site, state) = &model.credentials[n];
                        if *state == CredentialState::Retired {
                            return Err(VaultError::Retired);
                        }
                        if *site != scope.site {
                            return Err(VaultError::WrongSite);
                        }
                        if model.grant(&of, &id).is_some() {
                            return Err(VaultError::Taken);
                        }
                        let event = AuditEvent::Granted(id.clone());
                        model.record(&of, at, &scope.credential, &by, event);
                        let row = (of, id.clone(), scope.clone(), GrantState::Active);
                        model.grants.push(row);
                        Ok(())
                    });
                    (vault.grant(at, &by, id, scope), expected)
                }
                7 => {
                    let id = grant(random);
                    let expected = Model::holder(&by).and_then(|of| {
                        model.grant(&of, &id).ok_or(VaultError::NoSuchGrant)?;
                        model.end(at, &by, GrantState::Withdrawn, |holder, known, _| {
                            *holder == of && *known == id
                        });
                        Ok(())
                    });
                    (vault.withdraw(at, &by, &id), expected)
                }
                8 => {
                    let task = task(random);
                    model.end(at, &Asker::Core, GrantState::TaskEnded, |_, _, scope| {
                        scope.task == task
                    });
                    vault.end_task(at, &task);
                    (Ok(()), Ok(()))
                }
                9 if random.chance(2) => {
                    let id = credential(random);
                    let expected = Model::holder(&by).and_then(|of| {
                        let n = model
                            .credential(&of, &id)
                            .ok_or(VaultError::NoSuchCredential)?;
                        if model.credentials[n].3 == CredentialState::Retired {
                            return Err(VaultError::Retired);
                        }
                        model.credentials[n].3 = CredentialState::Retired;
                        model.record(&of, at, &id, &by, AuditEvent::Retired);
                        model.end(
                            at,
                            &by,
                            GrantState::CredentialRetired,
                            |holder, _, scope| *holder == of && scope.credential == id,
                        );
                        Ok(())
                    });
                    (vault.retire(at, &by, &id), expected)
                }
                _ => {
                    let mut attempt = SignInAttempt {
                        holder: person(random),
                        grant: grant(random),
                        agent: agent(random),
                        task: task(random),
                    };
                    let mut here = Some(site(random));
                    // Mostly what a grant covers, so that enough sign-ins go through.
                    let known = model.grant(&attempt.holder, &attempt.grant);
                    if let Some(n) = known.filter(|_| !random.chance(4)) {
                        let scope = &model.grants[n].2;
                        attempt.agent = scope.agent.clone();
                        attempt.task = scope.task.clone();
                        here = Some(scope.site.clone());
                    }
                    let mut page = Page {
                        first: here.clone().filter(|_| !random.chance(8)),
                        then: here,
                        looked: Cell::new(false),
                        refuses: random.chance(8),
                        typed: Vec::new(),
                    };
                    if random.chance(8) {
                        page.then = random.chance(2).then(|| site(random));
                    }
                    let manager = Manager {
                        locked: random.chance(8),
                        asked: RefCell::default(),
                    };
                    let expected = model.sign_in(at, &attempt, &page, manager.locked);
                    let real = vault.sign_in(at, &attempt, &manager, &mut page);

                    // Only a covered sign-in asks the source, once, for its own credential.
                    let scope = known.map(|n| &model.grants[n].2);
                    let last = model.records.last().map(|record| &record.4);
                    let read = known.is_some() && !matches!(last, Some(AuditEvent::Refused(..)));
                    let mine =
                        scope.map(|scope| (attempt.holder.clone(), scope.credential.clone()));
                    let asked: Vec<_> = mine.into_iter().filter(|_| read).collect();
                    assert_eq!(*manager.asked.borrow(), asked, "{context}");
                    let typed = match (&expected, asked.first()) {
                        (Ok(()), Some((of, id))) => vec![format!("{MARK} password {of} {id}")],
                        _ => Vec::new(),
                    };
                    assert_eq!(page.typed, typed, "{context}");
                    filled += typed.len();
                    stopped += usize::from(read && typed.is_empty());
                    refused += usize::from(known.is_some() && !read);
                    (real, expected)
                }
            };
            assert_eq!(real, expected, "{context}");
            if let Err(why) = real {
                assert!(!format!("{why} {why:?}").contains(MARK), "{context}");
            }
            model.check(&vault, &context);
        }
    }
    // The histories reach every kind of ending often, so agreement is not about empty vaults.
    assert!(
        filled > 400 && stopped > 400 && refused > 400,
        "{filled} filled, {stopped} stopped, {refused} refused"
    );
}

#[test]
fn a_read_is_on_record_even_when_the_source_or_the_form_breaks() {
    struct Breaks(bool);
    impl Source for Breaks {
        fn read(&self, _: &PersonId, _: &CredentialId) -> Result<SignInValues, SourceUnavailable> {
            assert!(!self.0, "the source breaks");
            Ok(SignInValues {
                account: Secret::new(MARK.into()),
                password: Secret::new(MARK.into()),
                one_time_code: None,
            })
        }
    }
    impl SignInForm for Breaks {
        fn site(&self) -> Option<Site> {
            Site::new(SITES[0]).ok()
        }
        fn fill(&mut self, _: &SignInValues) -> Result<(), FillFailed> {
            panic!("the form breaks")
        }
    }
    for source_breaks in [true, false] {
        let random = &mut Random(0);
        let (holder, credential, id) = (person(random), credential(random), grant(random));
        let (agent, task) = (agent(random), task(random));
        let by = Asker::Person(holder.clone());
        let (at, site) = (SystemTime::UNIX_EPOCH, Site::new(SITES[0]).unwrap());
        let mut vault = Vault::default();
        vault
            .add(at, &by, credential.clone(), site.clone())
            .unwrap();
        let scope = SignInScope {
            credential,
            agent: agent.clone(),
            task: task.clone(),
            site,
        };
        vault.grant(at, &by, id.clone(), scope).unwrap();
        let attempt = SignInAttempt {
            holder: holder.clone(),
            grant: id.clone(),
            agent,
            task,
        };
        let broke = catch_unwind(AssertUnwindSafe(|| {
            vault.sign_in(at, &attempt, &Breaks(source_breaks), &mut Breaks(false))
        }));
        assert!(broke.is_err());
        let last = &vault.audit_of(&holder).last().unwrap().event;
        assert_eq!(*last, AuditEvent::Read(id.clone()));
        // The vault still works, and the grant can still be taken back.
        vault.withdraw(at, &by, &id).unwrap();
        let last = &vault.audit_of(&holder).last().unwrap().event;
        assert_eq!(*last, AuditEvent::GrantWithdrawn(id));
        assert!(!format!("{vault:?}").contains(MARK));
    }
}

fn host(random: &mut Random) -> String {
    let labels = [
        "a",
        "b",
        "shop",
        "login",
        "example",
        "xn--shp-sna",
        "1",
        "my-shop",
    ];
    let count = 1 + random.below(4);
    let labels: Vec<_> = (0..count).map(|_| random.pick(&labels)).collect();
    labels.join(".")
}

#[test]
fn two_sites_are_the_same_exactly_when_host_and_port_are() {
    for seed in 0..20_000 {
        let random = &mut Random(seed);
        let host_a = host(random);
        let host_b = match random.below(4) {
            0 => host(random),
            1 => format!("login.{host_a}"),
            2 => format!("{host_a}.evil.test"),
            _ => host_a.clone(),
        };
        let ports = [None, Some(443), Some(8443), Some(80), Some(4430)];
        let (port_a, port_b) = (ports[random.below(5)], ports[random.below(5)]);
        let mut write = |host: &str, port: Option<u16>| {
            let port = port.map_or(String::new(), |port| format!(":{port}"));
            let text: String = format!("https://{host}{port}")
                .chars()
                .map(|c| {
                    if random.chance(3) {
                        c.to_ascii_uppercase()
                    } else {
                        c
                    }
                })
                .collect();
            Site::new(&text).unwrap_or_else(|_| panic!("seed {seed}: {text} is a site"))
        };
        let (a, b) = (write(&host_a, port_a), write(&host_b, port_b));
        let same = host_a == host_b && port_a.unwrap_or(443) == port_b.unwrap_or(443);
        assert_eq!(a == b, same, "seed {seed}: {a:?} {b:?}");
        assert_eq!(Site::new(a.as_str()), Ok(a), "seed {seed}");
    }
}

#[test]
fn every_port_is_read_exactly_and_none_wraps_around() {
    for port in 0..=u16::MAX {
        let site = Site::new(&format!("https://shop.example:{port}")).unwrap();
        let expected = match port {
            443 => "https://shop.example".to_owned(),
            _ => format!("https://shop.example:{port}"),
        };
        assert_eq!(site.as_str(), expected);
    }
    for port in [
        "65536",
        "65979",
        "4294967739",
        "18446744073709552059",
        "",
        "+443",
        "-443",
        " 443",
        "443 ",
        "0x1bb",
        "4_43",
        "٤٤٣",
        "４４３",
        "443:443",
        "443/",
        "443@evil.test",
    ] {
        let origin = format!("https://shop.example:{port}");
        assert_eq!(Site::new(&origin), Err(InvalidSite), "{origin:?}");
    }
}

#[test]
fn a_character_that_could_change_the_host_is_refused_wherever_it_stands() {
    // User names, paths, escapes, spaces, and letters that look or fold like ASCII ones.
    let foreign = "/@?#\\%&=*[]()<>\"'`{}|^$!,;+~ \t\r\n\0\u{7f}\u{a0}\u{ad}\u{200b}\u{200d}\u{202e}\
        \u{feff}öаеоｓ。．｡ßıſ\u{212a}٤";
    for origin in ["https://shop.example", "https://login.shop.example:8443"] {
        for at in 0..=origin.len() {
            for c in foreign.chars() {
                let text = format!("{}{c}{}", &origin[..at], &origin[at..]);
                assert_eq!(Site::new(&text), Err(InvalidSite), "{text:?}");
            }
        }
    }
    for text in [
        "https://shop.example.",
        "https://.shop.example",
        "https://.",
        "https://:443",
        "https://shop.example:443@evil.test",
        "https://user:word@shop.example",
        "https:shop.example",
        "https:/shop.example",
        "https:///shop.example",
        "wss://shop.example",
        "shop.example",
        "",
    ] {
        assert_eq!(Site::new(text), Err(InvalidSite), "{text:?}");
    }
}

#[test]
fn an_id_keeps_its_text_or_is_refused() {
    let parts = [
        "a",
        "민아",
        "👩‍👧",
        "é",
        " ",
        "\u{3000}",
        "\t",
        "\n",
        "\0",
        "\u{85}",
        "-",
        ":",
    ];
    for seed in 0..20_000 {
        let random = &mut Random(seed);
        let text: String = (0..random.below(5)).map(|_| random.pick(&parts)).collect();
        let edge = |c: Option<char>| c.is_none_or(char::is_whitespace);
        let bad = edge(text.chars().next())
            || edge(text.chars().last())
            || text.chars().any(char::is_control);
        match GrantId::new(text.as_str()) {
            Ok(id) => {
                assert!(!bad, "seed {seed}: {text:?}");
                assert_eq!((id.as_str(), id.to_string()), (text.as_str(), text.clone()));
            }
            Err(InvalidId) => assert!(bad, "seed {seed}: {text:?}"),
        }
    }
}
