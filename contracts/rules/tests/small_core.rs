//! A small core in memory: the least that keeps the five duties, and an engine that knows only the rules.

use std::collections::HashMap;
use std::sync::Mutex;

use psyche_rules::{
    Act, Agent, Area, Ask, Commit, Core, Define, Material, ModelCall, Permit, Person, Proposal,
    Provide, Reach, Receipt, Refusal, Run, Source, Stop, Verdict,
};
use tokio::sync::{Notify, watch};

#[derive(Default)]
struct SmallCore {
    /// By the id of the run and the id of the proposal.
    kept: Mutex<HashMap<(String, String), Proposal>>,
    stops: Mutex<HashMap<String, watch::Sender<bool>>>,
    /// The acts the person has agreed to, and those they were asked about.
    agreed: Mutex<Vec<Act>>,
    shown: Mutex<Vec<Act>>,
    /// Told when a model call has begun.
    asked: Notify,
}

impl SmallCore {
    fn signal(&self, run: &Run) -> watch::Receiver<bool> {
        let mut stops = self.stops.lock().unwrap();
        stops.entry(run.id.clone()).or_default().subscribe()
    }

    fn going(&self, run: &Run) -> Result<(), Refusal> {
        if self.is_stopped(run) {
            Err(Refusal::Stopped)
        } else {
            Ok(())
        }
    }

    /// Ends a call with its run. The stop is asked again after the reply, so one that came while the call was open wins.
    async fn unless_stopped<T>(
        &self,
        run: &Run,
        call: impl Future<Output = T>,
    ) -> Result<T, Refusal> {
        self.going(run)?;
        let reply = tokio::select! {
            biased;
            () = self.stopped(run) => return Err(Refusal::Stopped),
            reply = call => reply,
        };
        self.going(run)?;
        Ok(reply)
    }

    /// The model's reply. To "slow" it never comes, and to "late" it comes right behind a stop of the run.
    async fn reply(&self, run: &Run, text: &str) -> String {
        self.asked.notify_one();
        match text {
            "slow" => std::future::pending().await,
            "late" => self.stop(run).await.unwrap(),
            _ => {}
        }
        format!("Noted: {text}")
    }
}

impl Define for SmallCore {
    async fn agents(&self) -> Result<Vec<Agent>, Refusal> {
        Ok(vec![])
    }

    async fn agent(&self, _: &str) -> Result<Option<Agent>, Refusal> {
        Ok(None)
    }

    async fn areas(&self) -> Result<Vec<Area>, Refusal> {
        Ok(vec![])
    }

    async fn working_areas(&self) -> Result<Vec<Area>, Refusal> {
        Ok(vec![])
    }

    async fn person(&self) -> Result<Person, Refusal> {
        Ok(Person::default())
    }

    async fn working_lead(&self) -> Result<Option<String>, Refusal> {
        Ok(None)
    }

    async fn refines_itself(&self, _: &str) -> Result<bool, Refusal> {
        Ok(false)
    }
}

impl Provide for SmallCore {
    async fn material(&self, run: &Run, ask: &Ask) -> Result<Vec<Material>, Refusal> {
        self.going(run)?;
        let note = Material {
            kind: ask.kind.clone(),
            text: "The ferry leaves at nine.".into(),
            source: Source::Person,
            reach: Reach::Kept,
        };
        Ok([note].into_iter().take(ask.at_most).collect())
    }

    async fn answer(&self, run: &Run, call: &ModelCall) -> Result<String, Refusal> {
        self.unless_stopped(run, self.reply(run, &call.input)).await
    }

    async fn embed(&self, run: &Run, texts: &[String]) -> Result<Vec<Vec<f32>>, Refusal> {
        let vectors = async {
            let mut vectors = vec![];
            for text in texts {
                self.reply(run, text).await;
                vectors.push(vec![1.0]);
            }
            vectors
        };
        self.unless_stopped(run, vectors).await
    }
}

impl Permit for SmallCore {
    async fn permit(&self, run: &Run, act: &Act) -> Verdict {
        match act.kind.as_str() {
            _ if self.is_stopped(run) => Verdict::Refuse("the run is stopped".into()),
            "read" if act.loses.is_empty() => Verdict::Allow,
            _ if self.agreed.lock().unwrap().contains(act) => Verdict::Allow,
            _ => {
                self.shown.lock().unwrap().push(act.clone());
                Verdict::Refuse("the person has not agreed yet".into())
            }
        }
    }
}

impl Commit for SmallCore {
    async fn commit(&self, run: &Run, proposal: Proposal) -> Result<Receipt, Refusal> {
        // Held over the check and the write, so that no stop comes between them.
        let stops = self.stops.lock().unwrap();
        let mut kept = self.kept.lock().unwrap();
        let key = (run.id.clone(), proposal.id.clone());
        let receipt = Receipt {
            id: format!("{}/{}", run.id, proposal.id),
        };
        match kept.get(&key) {
            Some(first) if *first == proposal => return Ok(receipt),
            Some(_) => return Err(Refusal::Invalid("this id has another content".into())),
            None => {}
        }
        if stops.get(&run.id).is_some_and(|stop| *stop.borrow()) {
            return Err(Refusal::Stopped);
        }
        kept.insert(key, proposal);
        Ok(receipt)
    }
}

impl Stop for SmallCore {
    async fn stop(&self, run: &Run) -> Result<(), Refusal> {
        let mut stops = self.stops.lock().unwrap();
        stops.entry(run.id.clone()).or_default().send_replace(true);
        Ok(())
    }

    fn is_stopped(&self, run: &Run) -> bool {
        *self.signal(run).borrow()
    }

    async fn stopped(&self, run: &Run) {
        let mut signal = self.signal(run);
        signal
            .wait_for(|stopped| *stopped)
            .await
            .expect("the core keeps the sender");
    }
}

/// An engine: it reads, asks a model and proposes, on any core.
async fn note(core: &impl Core, run: &Run, about: &str) -> Result<Receipt, Refusal> {
    let act = act("read", "notes", &[]);
    if let Verdict::Refuse(reason) = core.permit(run, &act).await {
        return Err(Refusal::NotPermitted(reason));
    }
    let ask = Ask {
        kind: "note".into(),
        about: about.into(),
        at_most: 1,
    };
    let material = core.material(run, &ask).await?;
    let call = ModelCall {
        instructions: material.into_iter().map(|m| m.text).collect(),
        input: about.into(),
        max_output: Some(100),
        time_limit: None,
    };
    let body = core.answer(run, &call).await?;
    core.commit(run, proposal("1", &body)).await
}

fn act(kind: &str, content: &str, loses: &[&str]) -> Act {
    Act {
        kind: kind.into(),
        detail: format!("{kind} {content}"),
        content: content.into(),
        loses: loses.iter().map(|&line| line.into()).collect(),
    }
}

fn proposal(id: &str, body: &str) -> Proposal {
    Proposal {
        id: id.into(),
        kind: "note".into(),
        body: body.into(),
    }
}

fn run(id: &str) -> Run {
    Run {
        id: id.into(),
        agent: None,
        purpose: "notes".into(),
    }
}

#[tokio::test]
async fn an_engine_works_on_a_core_it_knows_only_by_the_rules() {
    let (core, run) = (SmallCore::default(), run("a"));
    let receipt = note(&core, &run, "ferry").await.unwrap();
    assert_eq!(core.kept.lock().unwrap().len(), 1);
    let again = proposal("1", "Noted: ferry");
    assert_eq!(core.commit(&run, again.clone()).await, Ok(receipt.clone()));
    let other = core.commit(&run, proposal("1", "other")).await;
    assert!(matches!(other, Err(Refusal::Invalid(_))), "{other:?}");
    core.stop(&run).await.unwrap();
    assert_eq!(core.commit(&run, again).await, Ok(receipt));
    assert_eq!(core.kept.lock().unwrap().len(), 1);
}

#[tokio::test]
async fn a_stop_ends_a_model_call_and_nothing_begins_after_it() {
    let core = SmallCore::default();
    let (slow, other) = (run("slow"), run("other"));
    let (ended, ()) = tokio::join!(note(&core, &slow, "slow"), async {
        core.asked.notified().await;
        core.stop(&slow).await.unwrap();
    });
    assert_eq!(ended, Err(Refusal::Stopped));
    assert_eq!(
        core.commit(&slow, proposal("late", "late")).await,
        Err(Refusal::Stopped)
    );
    assert_eq!(
        core.embed(&slow, &["ferry".into()]).await,
        Err(Refusal::Stopped)
    );
    let ask = Ask {
        kind: "note".into(),
        about: "ferry".into(),
        at_most: 1,
    };
    assert_eq!(core.material(&slow, &ask).await, Err(Refusal::Stopped));
    let act = act("read", "notes", &[]);
    assert!(matches!(core.permit(&slow, &act).await, Verdict::Refuse(_)));
    assert!(core.kept.lock().unwrap().is_empty());
    note(&core, &other, "ferry").await.unwrap();
}

#[tokio::test]
async fn a_stop_wins_over_a_reply_that_comes_right_behind_it() {
    let core = SmallCore::default();
    let call = ModelCall {
        instructions: String::new(),
        input: "late".into(),
        max_output: None,
        time_limit: None,
    };
    assert_eq!(core.answer(&run("a"), &call).await, Err(Refusal::Stopped));
    let texts = ["late".into()];
    assert_eq!(core.embed(&run("b"), &texts).await, Err(Refusal::Stopped));
}

#[tokio::test]
async fn a_permission_counts_for_the_same_act_only() {
    let (core, run) = (SmallCore::default(), run("a"));
    let send = act("send", "The ferry leaves at nine.", &[]);
    core.agreed.lock().unwrap().push(send.clone());
    assert_eq!(core.permit(&run, &send).await, Verdict::Allow);
    // The person reads the same line, but the text to be sent is another one.
    let changed = Act {
        content: "The ferry leaves at ten.".into(),
        ..send
    };
    assert!(matches!(
        core.permit(&run, &changed).await,
        Verdict::Refuse(_)
    ));
}

#[tokio::test]
async fn the_person_is_told_what_is_lost_before_it_is() {
    let (core, run) = (SmallCore::default(), run("a"));
    let put_back = act(
        "read",
        "notes as of Monday",
        &["notes: 3 lines written since"],
    );
    assert!(matches!(
        core.permit(&run, &put_back).await,
        Verdict::Refuse(_)
    ));
    assert_eq!(core.shown.lock().unwrap()[0].loses, put_back.loses);
    core.agreed.lock().unwrap().push(put_back.clone());
    assert_eq!(core.permit(&run, &put_back).await, Verdict::Allow);
    let more = Act {
        loses: vec!["notes: 5 lines written since".into()],
        ..put_back
    };
    assert!(matches!(core.permit(&run, &more).await, Verdict::Refuse(_)));
}
