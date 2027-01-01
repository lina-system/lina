// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
//! Random histories against plain models that read everything each time. A failure names its seed.

use std::collections::BTreeMap;

use lina_talk::sdk::*;

const SEEDS: u64 = 3_000;
const STEPS: usize = 50;
/// Empty, blank, several lines, and characters of one to four bytes.
const TEXTS: [&str; 7] = ["", " ", "a", "a\nb\n", "두 명", "👩‍👩‍👧", "e\u{301}"];

struct Random(u64);

impl Random {
    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let z = (self.0 ^ (self.0 >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        let z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        z ^ (z >> 31)
    }

    fn below(&mut self, end: usize) -> usize {
        (self.next() % end as u64) as usize
    }

    fn of<T: Copy>(&mut self, all: &[T]) -> T {
        all[self.below(all.len())]
    }

    /// Mostly near each other, so that the exact moment and a clock that went back are common.
    fn time(&mut self) -> u64 {
        self.of(&[0, 1, 9, 10, 11, 12, u64::MAX - 1, u64::MAX])
    }
}

#[derive(Clone, Debug, PartialEq)]
enum State {
    Pending(u64),
    Answered(String),
    Superseded(Option<String>),
    Joined(usize),
    TimedOut,
    Interrupted,
}

/// What a thread has to do, with no index. Turns are named by their place.
#[derive(Clone, Default)]
struct Model(Vec<(String, State)>);

impl Model {
    fn pending(&self, turn: usize) -> bool {
        matches!(self.0[turn].1, State::Pending(_))
    }

    fn opener(&self, turn: usize) -> usize {
        match self.0[turn].1 {
            State::Joined(into) => into,
            _ => turn,
        }
    }

    fn members(&self, opener: usize) -> Vec<usize> {
        let all = 0..self.0.len();
        all.filter(|&turn| turn == opener || self.0[turn].1 == State::Joined(opener))
            .collect()
    }

    fn hand_over(&mut self, opener: usize, into: usize) {
        for (_, state) in &mut self.0 {
            if *state == State::Joined(opener) {
                *state = State::Joined(into);
            }
        }
    }

    fn change(&mut self, turn: usize, allowed: bool, state: State) -> bool {
        if allowed {
            self.0[turn].1 = state;
        }
        allowed
    }

    fn queue(&mut self, text: &str, deadline: u64) -> usize {
        self.0.push((text.into(), State::Pending(deadline)));
        self.0.len() - 1
    }

    fn join(&mut self, turn: usize, into: usize) -> bool {
        let open = self.pending(turn) || self.opener(turn) != turn;
        let allowed = turn != into && open && self.pending(into);
        if self.change(turn, allowed, State::Joined(into)) {
            self.hand_over(turn, into);
        }
        allowed
    }

    fn correct(&mut self, turn: usize, text: &str, deadline: u64) -> Option<usize> {
        if turn + 1 != self.0.len() {
            return None;
        }
        let opener = self.opener(turn);
        let answer = match &self.0[opener].1 {
            State::Answered(answer) => Some(answer.clone()),
            _ => None,
        };
        if opener != turn || self.pending(opener) || answer.is_some() {
            self.0[turn].1 = State::Superseded(answer);
        }
        let new = self.queue(text, deadline);
        if opener != turn {
            self.0[opener].1 = State::Joined(new);
        }
        self.hand_over(opener, new);
        Some(new)
    }

    fn expire(&mut self, turn: usize, now: u64) -> bool {
        let due = matches!(self.0[turn].1, State::Pending(deadline) if now >= deadline);
        self.change(turn, due, State::TimedOut)
    }
}

fn state(turn: &Turn) -> State {
    match &turn.state {
        TurnState::Pending { deadline } => State::Pending(*deadline),
        TurnState::Answered(answer) => State::Answered(answer.clone()),
        TurnState::Superseded { answer } => State::Superseded(answer.clone()),
        TurnState::Joined { into } => State::Joined(into.index()),
        TurnState::TimedOut => State::TimedOut,
        TurnState::Interrupted => State::Interrupted,
    }
}

fn places<'a>(turns: impl Iterator<Item = &'a Turn>) -> Vec<usize> {
    turns.map(|turn| turn.id.index()).collect()
}

fn agree(thread: &Thread, model: &Model, context: &str) {
    assert_eq!(thread.turns().len(), model.0.len(), "{context}");
    let mut covered = vec![];
    for (place, turn) in thread.turns().iter().enumerate() {
        let (text, wanted) = &model.0[place];
        assert_eq!(turn.id.index(), place, "{context}");
        assert_eq!((&turn.request, &state(turn)), (text, wanted), "{context}");
        assert_eq!(
            thread.is_pending(turn.id),
            model.pending(place),
            "{context}"
        );

        let opener = thread.opener(turn.id);
        assert_eq!(opener.index(), model.opener(place), "{context}");
        assert_eq!(
            thread.opener(opener),
            opener,
            "a chain of openers: {context}"
        );

        let members = places(thread.members(turn.id));
        assert_eq!(
            members,
            model.members(place),
            "members of {place}: {context}"
        );
        let texts: Vec<_> = members.iter().map(|&i| &*model.0[i].0).collect();
        assert_eq!(thread.request(turn.id), texts.join("\n"), "{context}");
        if opener == turn.id {
            covered.extend(members);
        }
    }
    covered.sort_unstable();
    let all: Vec<_> = (0..model.0.len()).collect();
    assert_eq!(covered, all, "one opener for each request: {context}");
}

#[test]
fn any_history_of_a_thread_agrees_with_a_model_that_reads_every_turn() {
    let mut happened = [0usize; 12];
    for seed in 0..SEEDS {
        let mut random = Random(seed);
        let (mut thread, mut model) = (Thread::new(1), Model::default());
        // Its ids have the same places, and the first thread knows none of them.
        let mut other = Thread::new(2);
        for step in 0..STEPS {
            let (text, time) = (random.of(&TEXTS), random.time());
            let kind = if model.0.is_empty() {
                1
            } else {
                random.below(12)
            };
            let last = model.0.len().saturating_sub(1);
            // Late turns are the usual ones, and a correction only takes the last.
            let mut pick = || match random.below(3) {
                0 => last,
                1 => last - random.below(last.min(4) + 1),
                _ => random.below(last + 1),
            };
            let (at, to) = (pick(), pick());
            let context = format!("seed {seed}, step {step}, kind {kind}, turn {at}, to {to}");
            let id = |place: usize| thread.turns()[place].id;
            let done = match kind {
                0 => {
                    let waits = !model.0.is_empty() && model.pending(last);
                    model.change(last, waits, State::Superseded(None));
                    thread.start(text, time).index() == model.queue(text, time)
                }
                1 => {
                    other.queue(text, time);
                    thread.queue(text, time).index() == model.queue(text, time)
                }
                2 | 3 => {
                    let (from, into) = (id(at), id(to));
                    let done = thread.join(from, into);
                    assert_eq!(done, model.join(at, to), "{context}");
                    done
                }
                4 | 5 => {
                    let (id, mut rest) = (id(at), places(thread.members(thread.opener(id(at)))));
                    let opener = thread.opener(id);
                    let (done, ended) = match kind {
                        4 => (thread.reopen(id), State::Pending(u64::MAX)),
                        _ => (thread.leave(id), State::Interrupted),
                    };
                    let joined = model.opener(at) != at;
                    assert_eq!(done, model.change(at, joined, ended), "{context}");
                    // Nobody else moves with it.
                    rest.retain(|&member| !done || member != at);
                    assert_eq!(places(thread.members(opener)), rest, "{context}");
                    done
                }
                6 => {
                    let done = thread.begin(id(at), time);
                    let waits = model.pending(at);
                    assert_eq!(
                        done,
                        model.change(at, waits, State::Pending(time)),
                        "{context}"
                    );
                    done
                }
                7 => {
                    let done = thread.reword(id(at), text);
                    assert_eq!(done, model.pending(model.opener(at)), "{context}");
                    if done {
                        model.0[at].0 = text.into();
                    }
                    done
                }
                8 => {
                    let new = thread.correct(id(at), text, time).map(TurnId::index);
                    assert_eq!(new, model.correct(at, text, time), "{context}");
                    new.is_some()
                }
                9 => {
                    let done = thread.answer(id(at), time, text);
                    let waits = !model.expire(at, time) && model.pending(at);
                    let answered = model.change(at, waits, State::Answered(text.into()));
                    assert_eq!(done, answered, "{context}");
                    done
                }
                10 => {
                    let done = thread.expire(id(at), time);
                    assert_eq!(done, model.expire(at, time), "{context}");
                    done
                }
                _ => {
                    let done = thread.interrupt(id(at));
                    let waits = model.pending(at);
                    assert_eq!(
                        done,
                        model.change(at, waits, State::Interrupted),
                        "{context}"
                    );
                    done
                }
            };
            happened[kind] += usize::from(done);

            if let Some(stranger) = other.turns().last().map(|turn| turn.id) {
                let own = thread.turns()[0].id;
                assert!(!thread.is_pending(stranger) && !thread.reword(stranger, "x"));
                assert!(!thread.join(stranger, own) && !thread.join(own, stranger));
                assert!(!thread.reopen(stranger) && !thread.leave(stranger));
                assert!(!thread.begin(stranger, 1) && !thread.expire(stranger, u64::MAX));
                assert!(!thread.answer(stranger, 0, "x") && !thread.interrupt(stranger));
                assert!(thread.correct(stranger, "x", 1).is_none());
                assert_eq!(thread.members(stranger).count(), 0);
            }
            agree(&thread, &model, &context);
        }
    }
    assert!(happened.iter().all(|&count| count > 200), "{happened:?}");
}

#[test]
fn a_deadline_is_exact_and_an_ended_turn_never_answers() {
    for deadline in [0, 1, 2_000, 10_000, u64::MAX - 1, u64::MAX] {
        for now in [
            0,
            deadline.saturating_sub(1),
            deadline,
            deadline.saturating_add(1),
            u64::MAX,
        ] {
            let mut thread = Thread::new(1);
            let (asked, checked) = (thread.queue("", deadline), thread.queue("", deadline));
            let in_time = now < deadline;
            assert_eq!(
                thread.answer(asked, now, ""),
                in_time,
                "{now} of {deadline}"
            );
            assert_eq!(thread.expire(checked, now), !in_time, "{now} of {deadline}");
            // The clock goes back. What ended stays as it was.
            assert!(in_time || !thread.answer(checked, 0, "late"));
            assert!(!thread.answer(asked, 0, "late") && !thread.begin(asked, u64::MAX));
            assert!(!thread.expire(asked, u64::MAX) && !thread.interrupt(asked));
        }
    }
}

#[test]
fn only_the_account_that_wrote_a_draft_ever_sees_it() {
    let mut seen = 0;
    for seed in 0..SEEDS {
        let mut random = Random(seed);
        let mut drafts = Drafts::default();
        // The account with its refusal, and its drafts.
        let mut session: Option<(u64, bool)> = None;
        let mut kept = BTreeMap::new();
        for step in 0..STEPS {
            let context = format!("seed {seed}, step {step}");
            let account = random.of(&[0, 1, u64::MAX]);
            let number = random.of(&[0, u64::MAX]);
            let place = random.of(&[Place::Conversation(number), Place::Goal(number)]);
            match random.below(12) {
                0 | 1 => {
                    drafts.sign_in(account);
                    if session.is_none_or(|(id, _)| id != account) {
                        kept.clear();
                    }
                    session = Some((account, true));
                }
                2 => {
                    drafts.deny_token();
                    session = session.map(|(id, _)| (id, false));
                }
                3 => {
                    drafts.logout();
                    session = None;
                    kept.clear();
                }
                _ => {
                    // `version` is the document's, so a later draft can have a lower one.
                    let (text, position) = (random.of(&TEXTS), random.below(3));
                    let version = random.time();
                    let draft = Draft {
                        text: text.into(),
                        position,
                        version,
                    };
                    let saved = drafts.save(account, place, draft);
                    assert_eq!(saved, session == Some((account, true)), "{context}");
                    if saved {
                        kept.insert(place, (text, position, version));
                    }
                }
            }
            for number in [0, u64::MAX] {
                for place in [Place::Conversation(number), Place::Goal(number)] {
                    let reader = session.filter(|(_, active)| *active).map(|(id, _)| id);
                    let wanted = reader.and_then(|_| kept.get(&place).copied());
                    let asked = |id, at| {
                        assert_eq!((Some(id), at), (reader, place), "{context}");
                        true
                    };
                    let found = drafts.restore(place, asked);
                    let found = found.map(|d| (&*d.text, d.position, d.version));
                    assert_eq!(found, wanted, "{context}");
                    assert!(drafts.restore(place, |_, _| false).is_none(), "{context}");
                    seen += usize::from(found.is_some());
                }
            }
        }
    }
    assert!(seen > 10_000, "{seen}");
}

#[test]
fn a_promise_is_reported_once_and_alerts_at_most_once() {
    let mut alerts = 0;
    for seed in 0..SEEDS {
        let mut random = Random(seed);
        let mut thread = Thread::new(1);
        // The text, and whether its alert still waits.
        let mut kept: BTreeMap<Promise, (&str, bool)> = BTreeMap::new();
        for step in 0..STEPS {
            let context = format!("seed {seed}, step {step}");
            let id = random.of(&[0, 1]);
            let promise = Promise {
                id,
                due: random.time(),
            };
            let (now, text) = (random.time(), random.of(&TEXTS));
            let yes = random.below(2) == 0;
            if random.below(2) == 0 {
                let new = now >= promise.due && !kept.contains_key(&promise);
                assert_eq!(thread.record(promise, now, text, yes), new, "{context}");
                if new {
                    kept.insert(promise, (text, yes));
                }
            } else {
                let waits = kept.get_mut(&promise).filter(|(_, waits)| *waits);
                let wanted = waits.map(|(text, waits)| {
                    *waits = false;
                    *text
                });
                let mut asked = false;
                let taken = thread.take_alert(promise, |which| {
                    asked = which == promise;
                    yes
                });
                assert_eq!(taken, wanted.filter(|_| yes), "{context}");
                alerts += usize::from(taken.is_some());
                assert_eq!(asked, wanted.is_some(), "{context}");
            }
            let reports = thread.reports().iter();
            let reports = reports.map(|(key, r)| (*key, (&*r.text, r.alert == Alert::Pending)));
            assert!(
                reports.eq(kept.iter().map(|(key, kept)| (*key, *kept))),
                "{context}"
            );
        }
    }
    assert!(alerts > 1_000, "{alerts}");
}
