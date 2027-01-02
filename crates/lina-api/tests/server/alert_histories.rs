// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
//! Random histories of Telegram alerts through the routes of the bridge, compared with a plain model: what
//! has arrived or may have arrived is never sent again, and what certainly did not arrive is.
//!
//! `lina-psyche-bridge` runs the same histories on PostgreSQL. The seeds are fixed, so a failure comes back
//! on every run. Its message names the seed and the step.

use lina_api::backend::*;
use lina_api::json::Json;

use crate::common::{Host, Script, TOKEN};

pub const BOT: i64 = 7;
/// Telegram's limit for one message, in UTF-16 units.
const MESSAGE: usize = 4096;

/// `SplitMix64`.
pub struct Random(pub u64);

impl Random {
    pub fn below(&mut self, end: usize) -> usize {
        self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        usize::try_from((z ^ (z >> 31)) % end as u64).unwrap()
    }

    /// One to three parts, with characters of one and two units on both sides of each limit.
    fn text(&mut self) -> String {
        let length = [5, MESSAGE - 1, MESSAGE, MESSAGE + 1, 2 * MESSAGE + 3][self.below(5)];
        let mut text = String::new();
        let mut units = 0;
        while units < length {
            let c = ['a', '가', '\u{1f600}', '\u{200d}', '\n'][self.below(5)];
            units += c.len_utf16();
            text.push(c);
        }
        text
    }
}

pub fn post(host: &Host, route: &str, body: &str) -> (u16, Json) {
    let answer = host.raw(&format!(
        "POST /api/lina/telegram/{route} HTTP/1.1\r\nX-Lina-Token: {TOKEN}\r\nX-Lina-Client: telegram\r\nContent-Length: {}\r\n\r\n{body}",
        body.len()
    ));
    let (head, body) = answer.split_once("\r\n\r\n").unwrap();
    let status = head.split(' ').nth(1).unwrap().parse().unwrap();
    (status, Json::parse(body).unwrap())
}

/// The key, the attempt and the text of the next send, or the status of a refusal.
pub fn claim(host: &Host) -> Result<Option<(String, i64, String)>, u16> {
    let (status, answer) = post(host, "outbox/claim", &format!(r#"{{"bot":{BOT}}}"#));
    let send = answer.get("send").ok_or(status)?;
    let Some(&Json::Int(attempt)) = send.get("attempt") else {
        return Ok(None);
    };
    let text = |name| send.text_at(&[name]).unwrap().to_owned();
    Ok(Some((text("key"), attempt, text("text"))))
}

pub fn receipt(host: &Host, key: &str, attempt: i64, outcome: AlertOutcome) -> u16 {
    let (outcome, code) = match outcome {
        AlertOutcome::Received => ("received", "null"),
        AlertOutcome::NotReceived { .. } => ("not_received", "429"),
        AlertOutcome::Refused => ("not_received", "400"),
        AlertOutcome::Unknown => ("outcome_unknown", "null"),
    };
    let body = format!(
        r#"{{"bot":{BOT},"key":"{key}","attempt":{attempt},"outcome":"{outcome}","error_code":{code}}}"#
    );
    post(host, "outbox/receipt", &body).0
}

/// A reply to a Telegram message with the steps that its alert made before the ledger. Returns the alert.
pub fn write_reply(store: &mut dyn StoreBackend, text: &str, steps: &[AlertStep]) -> Uuid {
    let request = Uuid::random().unwrap();
    let alert = Uuid::derived("alert", request, 0);
    let key = |request_id, log_seq| LogKey {
        request_id,
        log_seq,
    };
    let asked = Entry::Asked {
        text: "hello".into(),
        corrects: None,
        arrival: Arrival::Replaced,
        at: 1,
        deadline: u64::MAX / 4,
        telegram: Some(BOT),
    };
    let outcome = Outcome::Reply(Reply::Text(text.into()));
    let ended = Entry::Ended { outcome, at: 2 };
    store.append(key(request, 0), request, &asked).unwrap();
    store
        .append(key(request, LogKey::END), request, &ended)
        .unwrap();
    for (seq, step) in (0..).zip(steps) {
        let entry = Entry::Alerted { step: *step, at: 3 };
        store.append(key(alert, seq), alert, &entry).unwrap();
    }
    alert
}

#[derive(Clone, Copy, PartialEq)]
enum Now {
    Due,
    /// It may have arrived.
    Out,
    Ended,
}

/// What may be true of one alert, in its simplest form.
struct Model {
    id: Uuid,
    texts: Vec<String>,
    part: usize,
    now: Now,
    /// The part and number of every attempt that was made.
    made: Vec<(usize, i64)>,
    /// The attempts from before the ledger.
    old: i64,
    /// A claim had no answer, so the next attempt was made or not.
    lost: bool,
    /// How many attempts were made when older data came back. The bridge ended with the core then, so
    /// nobody says any more what became of them.
    silent: usize,
    /// One of them may have arrived. It is never sent again, or only if it was lost before it was made.
    gone: bool,
}

impl Model {
    fn next(&self) -> i64 {
        let in_ledger = |(part, number): &&(usize, i64)| *part == self.part && *number > self.old;
        self.old + self.made.iter().filter(in_ledger).count() as i64 + 1
    }

    /// The core goes on with a backup of its data. What was sent since stays sent.
    fn restored(&mut self) {
        self.silent = self.made.len();
        self.gone |= self.now == Now::Out || self.lost;
    }

    fn arrives(&mut self) {
        if self.part + 1 == self.texts.len() {
            self.now = Now::Ended;
        } else {
            self.lost = false;
            self.part += 1;
            self.now = Now::Due;
        }
    }

    fn told(&mut self, part: usize, attempt: i64, outcome: AlertOutcome) {
        if part != self.part || self.now == Now::Ended {
            return;
        }
        if outcome == AlertOutcome::Received {
            return self.arrives();
        }
        if self.now == Now::Out && self.made.last() == Some(&(part, attempt)) {
            match outcome {
                AlertOutcome::NotReceived { retry_after_ms: 0 } => self.now = Now::Due,
                AlertOutcome::Refused => self.now = Now::Ended,
                _ => {}
            }
        }
    }

    /// Writes an alert with a random past from before the ledger if `past`, or with none.
    fn write(store: &mut dyn StoreBackend, random: &mut Random, past: bool) -> Self {
        let text = random.text();
        let (mut texts, mut units) = (vec![String::new()], 0);
        for c in text.chars() {
            units += c.len_utf16();
            if units > MESSAGE {
                texts.push(String::new());
                units = c.len_utf16();
            }
            texts.last_mut().unwrap().push(c);
        }
        let mut model = Self {
            id: Uuid::NIL,
            texts,
            part: 0,
            now: Now::Due,
            made: vec![],
            old: 0,
            lost: false,
            silent: 0,
            gone: false,
        };
        let mut steps = vec![];
        let attempts = [0, 0, 1, 2, 5][random.below(5)];
        for _ in 0..if past { attempts } else { 0 } {
            let (part, last) = (model.part, model.part + 1 == model.texts.len());
            model.old += 1;
            model.made.push((part, model.old));
            model.now = Now::Out;
            steps.push(AlertStep::Attempted { last });
            let (step, outcome) = match random.below(8) {
                0 => break,
                1 => (AlertStep::Refused, AlertOutcome::Refused),
                2..=4 => (AlertStep::Received, AlertOutcome::Received),
                _ => (
                    AlertStep::NotReceived,
                    AlertOutcome::NotReceived { retry_after_ms: 0 },
                ),
            };
            steps.push(step);
            model.told(part, model.old, outcome);
            if model.now == Now::Ended {
                break;
            }
        }
        model.id = write_reply(store, &text, &steps);
        model
    }
}

/// One run of the core after another, and the bridge that outlives them.
struct History<S> {
    start: S,
    host: Option<Host>,
    alerts: Vec<Model>,
    seed: u64,
    step: usize,
    sent: usize,
}

impl<S: Fn(&Script) -> Host> History<S> {
    fn host(&self) -> &Host {
        self.host.as_ref().unwrap()
    }

    fn restart(&mut self) {
        // The next one waits for the lock of this one.
        self.host = None;
        self.host = Some((self.start)(&Script::default()));
    }

    /// After a fault that leaves open what was saved, only a restart helps.
    fn restart_if_down(&mut self) {
        if self.host().get("/health/ready").status != 200 {
            self.restart();
        }
    }

    fn claim(&mut self) {
        let at = format!("seed {}, step {}", self.seed, self.step);
        let answer = claim(self.host());
        let due = self.alerts.iter().position(|alert| alert.now == Now::Due);
        let (key, attempt, text) = match answer {
            Ok(Some(send)) => send,
            Ok(None) => {
                let due = self.alerts.iter().find(|a| a.now == Now::Due && !a.lost);
                assert!(due.is_none(), "{at}: a due part is held back");
                return;
            }
            Err(status) => {
                assert!(status == 503 || status == 409, "{at}: {status}");
                // The first that is due, unless an earlier claim already took it unseen.
                for alert in &mut self.alerts {
                    alert.lost |= alert.now == Now::Due;
                }
                return self.restart_if_down();
            }
        };
        assert!(due.is_some(), "{at}: {key} may have arrived");
        let (id, part) = key.split_once(':').unwrap();
        let alert = self.alerts.iter_mut().find(|a| a.id.to_string() == id);
        let alert = alert.unwrap();
        assert!(alert.now == Now::Due, "{at}: {key} is sent again");
        assert_eq!(part, alert.part.to_string(), "{at}");
        assert!(text == alert.texts[alert.part], "{at}: another text");
        // A higher one would mean that an attempt nobody heard of is repeated.
        assert_eq!(attempt, alert.next(), "{at}: {key}");
        alert.made.push((alert.part, attempt));
        alert.now = Now::Out;
        alert.lost = false;
        alert.gone = false;
        self.sent += 1;
    }

    /// The bridge repeats a receipt until it is taken. Whether there was such an attempt.
    fn tell(&mut self, index: usize, part: usize, attempt: i64, outcome: AlertOutcome) -> bool {
        let key = format!("{}:{part}", self.alerts[index].id);
        for _ in 0..5 {
            let status = receipt(self.host(), &key, attempt, outcome);
            if status != 503 {
                let at = format!("seed {}, step {}: {key}", self.seed, self.step);
                assert!(status == 200 || status == 404, "{at}: {status}");
                return status == 200;
            }
            self.restart_if_down();
        }
        panic!("seed {}, step {}: no answer", self.seed, self.step);
    }

    /// The bridge finds out what became of a claim without an answer.
    fn find(&mut self, index: usize) {
        let (part, next) = (self.alerts[index].part, self.alerts[index].next());
        if self.tell(
            index,
            part,
            next,
            AlertOutcome::NotReceived { retry_after_ms: 0 },
        ) {
            self.alerts[index].made.push((part, next));
        }
        self.alerts[index].lost = false;
    }

    fn receipt(&mut self, random: &mut Random) {
        const OUTCOMES: [AlertOutcome; 8] = [
            AlertOutcome::Received,
            AlertOutcome::Received,
            AlertOutcome::Received,
            AlertOutcome::NotReceived { retry_after_ms: 0 },
            AlertOutcome::NotReceived { retry_after_ms: 0 },
            AlertOutcome::Unknown,
            AlertOutcome::Unknown,
            AlertOutcome::Refused,
        ];
        let index = random.below(self.alerts.len());
        let outcome = OUTCOMES[random.below(OUTCOMES.len())];
        let alert = &self.alerts[index];
        let at = format!("seed {}, step {}: {}", self.seed, self.step, alert.id);
        if alert.gone {
            return;
        }
        if alert.lost && random.below(4) == 0 {
            return self.find(index);
        }
        if alert.made.len() == alert.silent || (!alert.lost && random.below(8) == 0) {
            let (part, attempt) =
                [(alert.part, alert.next()), (alert.part + 1, 1)][random.below(2)];
            if !alert.lost {
                assert!(
                    !self.tell(index, part, attempt, outcome),
                    "{at}: no such attempt"
                );
            }
            return;
        }
        // Mostly the latest attempt, and otherwise one from any time.
        let late = random.below(3) == 0;
        let place = if late {
            alert.silent + random.below(alert.made.len() - alert.silent)
        } else {
            alert.made.len() - 1
        };
        let (part, attempt) = alert.made[place];
        assert!(
            self.tell(index, part, attempt, outcome),
            "{at}: {attempt} was made"
        );
        self.alerts[index].told(part, attempt, outcome);
    }
}

/// Runs one history on `store`, which `start` opens again and again. `trouble` may let one of the next
/// writes fail, and `calm` takes that back. `down` can back the data up while no core runs, or bring a
/// backup back, and says whether it did. Attempts from before the ledger are in no ledger, so there are
/// none then.
pub fn run(
    seed: u64,
    steps: usize,
    mut store: impl StoreBackend,
    start: impl Fn(&Script) -> Host,
    trouble: impl Fn(&mut Random),
    calm: impl Fn(),
    down: Option<&dyn Fn(&mut Random) -> bool>,
) {
    let mut random = Random(seed);
    store.open().unwrap();
    let alerts = (0..8).map(|_| Model::write(&mut store, &mut random, down.is_none()));
    let alerts = alerts.collect();
    drop(store);
    let mut history = History {
        start,
        host: None,
        alerts,
        seed,
        step: 0,
        sent: 0,
    };
    history.restart();
    for step in 0..steps {
        history.step = step;
        match random.below(24) {
            0 => {
                history.host = None;
                if down.is_some_and(|down| down(&mut random)) {
                    history.alerts.iter_mut().for_each(Model::restored);
                }
                history.restart();
            }
            1..=3 => trouble(&mut random),
            4..=12 => history.claim(),
            _ => history.receipt(&mut random),
        }
    }
    // In the end everything that can still arrive does, each part once and in order.
    calm();
    history.restart();
    for index in 0..history.alerts.len() {
        history.step += 1;
        if history.alerts[index].gone {
            continue;
        }
        if history.alerts[index].lost {
            history.find(index);
        }
        if history.alerts[index].now == Now::Out {
            let (part, attempt) = *history.alerts[index].made.last().unwrap();
            assert!(history.tell(
                index,
                part,
                attempt,
                AlertOutcome::NotReceived { retry_after_ms: 0 }
            ));
            history.alerts[index].told(
                part,
                attempt,
                AlertOutcome::NotReceived { retry_after_ms: 0 },
            );
        }
    }
    let open = |alert: &Model| alert.now != Now::Ended && !alert.gone;
    while history.alerts.iter().any(open) {
        history.step += 1;
        history.claim();
        let out = history
            .alerts
            .iter()
            .position(|a| a.now == Now::Out && !a.gone);
        let index = out.expect("a part was handed out");
        let (part, attempt) = *history.alerts[index].made.last().unwrap();
        assert!(history.tell(index, part, attempt, AlertOutcome::Received));
        history.alerts[index].told(part, attempt, AlertOutcome::Received);
    }
    history.restart();
    history.claim();
    assert!(history.sent > 0, "seed {seed} sent nothing");
}
