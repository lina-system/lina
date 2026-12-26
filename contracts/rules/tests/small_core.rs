//! A small core in memory: the least that keeps the five duties, and an engine that knows only the rules.

use std::collections::HashMap;
use std::sync::Mutex;

use psyche_rules::{
    Act, Agent, Ask, Commit, Core, Define, Material, ModelCall, Permit, Proposal, Provide, Receipt,
    Refusal, Run, Source, Stop, Verdict,
};
use tokio::sync::{Notify, watch};

#[derive(Default)]
struct SmallCore {
    kept: Mutex<Vec<Proposal>>,
    stops: Mutex<HashMap<String, watch::Sender<bool>>>,
    /// Told when a model call has begun.
    asked: Notify,
}

impl SmallCore {
    fn signal(&self, run: &Run) -> watch::Receiver<bool> {
        let mut stops = self.stops.lock().unwrap();
        stops.entry(run.id.clone()).or_default().subscribe()
    }
}

impl Define for SmallCore {
    async fn agents(&self) -> Result<Vec<Agent>, Refusal> {
        Ok(vec![])
    }
}

impl Provide for SmallCore {
    async fn material(&self, _: &Run, ask: &Ask) -> Result<Vec<Material>, Refusal> {
        let note = Material {
            kind: ask.kind.clone(),
            text: "The ferry leaves at nine.".into(),
            source: Source::Person,
            may_keep: true,
        };
        Ok([note].into_iter().take(ask.at_most).collect())
    }

    /// A model that answers "slow" only when the run is stopped, which is never an answer.
    async fn answer(&self, run: &Run, call: &ModelCall) -> Result<String, Refusal> {
        self.asked.notify_one();
        if call.input == "slow" {
            self.stopped(run).await;
            return Err(Refusal::Stopped);
        }
        Ok(format!("Noted: {}", call.input))
    }
}

impl Permit for SmallCore {
    async fn permit(&self, _: &Run, act: &Act) -> Verdict {
        match act.kind.as_str() {
            "read" => Verdict::Allow,
            _ => Verdict::Refuse("only reading is allowed here".into()),
        }
    }
}

impl Commit for SmallCore {
    async fn commit(&self, run: &Run, proposal: Proposal) -> Result<Receipt, Refusal> {
        // Held over the check and the write, so that no stop comes between them.
        let stops = self.stops.lock().unwrap();
        if stops.get(&run.id).is_some_and(|stop| *stop.borrow()) {
            return Err(Refusal::Stopped);
        }
        let mut kept = self.kept.lock().unwrap();
        kept.push(proposal);
        Ok(Receipt {
            id: kept.len().to_string(),
        })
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
    let act = Act {
        kind: "read".into(),
        detail: "Read the notes".into(),
    };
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
        max_output: 100,
    };
    let body = core.answer(run, &call).await?;
    core.commit(
        run,
        Proposal {
            kind: "note".into(),
            body,
        },
    )
    .await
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
    let core = SmallCore::default();
    let receipt = note(&core, &run("a"), "ferry").await.unwrap();
    assert_eq!(receipt.id, "1");
    assert_eq!(core.kept.lock().unwrap()[0].body, "Noted: ferry");
}

#[tokio::test]
async fn a_stop_ends_a_model_call_and_a_late_result_is_not_kept() {
    let core = SmallCore::default();
    let (slow, other) = (run("slow"), run("other"));
    let (ended, ()) = tokio::join!(note(&core, &slow, "slow"), async {
        core.asked.notified().await;
        core.stop(&slow).await.unwrap();
    });
    assert_eq!(ended, Err(Refusal::Stopped));
    let late = Proposal {
        kind: "note".into(),
        body: "late".into(),
    };
    assert_eq!(core.commit(&slow, late).await, Err(Refusal::Stopped));
    assert!(core.kept.lock().unwrap().is_empty());
    assert!(core.is_stopped(&slow) && !core.is_stopped(&other));
    note(&core, &other, "ferry").await.unwrap();
}
