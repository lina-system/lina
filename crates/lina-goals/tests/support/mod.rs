// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
//! Random plans and acts, the same for every run of a seed.

use lina_goals::sdk::*;

/// SplitMix64. A failing case names its seed.
pub struct Random(pub u64);

impl Random {
    pub fn below(&mut self, limit: u64) -> u64 {
        self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut word = self.0;
        word = (word ^ (word >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        word = (word ^ (word >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        (word ^ (word >> 31)) % limit
    }

    pub fn chance(&mut self, one_in: u64) -> bool {
        self.below(one_in) == 0
    }

    pub fn pick<'a, T>(&mut self, all: &'a [T]) -> Option<&'a T> {
        (!all.is_empty()).then(|| &all[self.below(all.len() as u64) as usize])
    }
}

fn step(random: &mut Random, id: StepId, earlier: &[Step]) -> Step {
    let mut step = Step::new(id);
    if random.chance(6) {
        step.kind = StepKind::Delegated("buyer".into());
    }
    if random.chance(3) {
        let site = random.below(2).to_string();
        step.needs.push(Access::Login(site));
    }
    if !random.chance(4) {
        step.outputs.insert("ok".into(), OutputType::Bool);
    }
    for _ in 0..random.below(3) {
        let Some(source) = random.pick(earlier) else {
            break;
        };
        step.after.push(source.id);
        if source.outputs.is_empty() {
            continue;
        }
        if random.chance(2) {
            step.when = Some(Condition {
                step: source.id,
                field: "ok".into(),
                equals: TypedOutput::Bool(random.chance(2)),
            });
        } else if step.uses.is_empty() && !step.outputs.is_empty() {
            step.uses.push(Input {
                step: source.id,
                field: "ok".into(),
                repeat_as: "ok".into(),
            });
        }
    }
    step
}

/// A plan of new steps, or an edit of the plan before it. The edit can be invalid.
pub fn plan(random: &mut Random, before: &[PlanVersion]) -> Vec<Step> {
    let used = before.iter().flat_map(|plan| &plan.steps);
    let mut next = used.map(|step| step.id).max().unwrap_or(0) + 1;
    let mut steps = vec![];
    for old in before.last().map_or(&[][..], |plan| &plan.steps) {
        match random.below(8) {
            0 => {}
            1 => {
                let mut new = step(random, next, &steps);
                new.replaces = Some(old.id);
                steps.push(new);
                next += 1;
            }
            _ => steps.push(old.clone()),
        }
    }
    for _ in 0..1 + random.below(if before.is_empty() { 6 } else { 2 }) {
        steps.push(step(random, next, &steps));
        next += 1;
    }
    steps
}

fn goal(random: &mut Random, id: u64) -> Goal {
    Goal::new(id, "jun", "lina", "print the guide", plan(random, &[])).expect("valid plan")
}

/// What the step has to report: what it repeats, and any value for the rest.
pub fn outputs(random: &mut Random, goal: &Goal, run: RunId) -> Outputs {
    let run = goal.run(run).expect("own run");
    let step = goal.plan().steps.iter().find(|step| step.id == run.step);
    let Some(step) = step.filter(|step| !step.outputs.is_empty()) else {
        return Outputs::new();
    };
    let repeated = step.uses.first().map(|input| {
        let source = goal.run(run.inputs[&input.step]).expect("own run");
        let RunState::Reported(values) = &source.state else {
            panic!("{run:?} rests on {source:?}")
        };
        values["ok"].clone()
    });
    let value = repeated.unwrap_or(TypedOutput::Bool(random.chance(2)));
    [("ok".into(), value)].into()
}

/// Everything that can be seen of a goal, apart from its offers and requests.
pub fn seen(goal: &Goal) -> String {
    let steps = &goal.plan().steps;
    let states: Vec<_> = steps.iter().map(|step| goal.state(step.id)).collect();
    let records: Vec<_> = (1..=goal.plan_version())
        .map(|version| goal.record(version))
        .collect();
    format!(
        "{:?} {:?} {:?} {states:?} {records:?} {:?} {:?} {:?} {:?} {:?}",
        goal.ending(),
        goal.agent(),
        goal.runs(),
        goal.evidence(),
        goal.judgments(),
        goal.wrong_values(),
        goal.progress(),
        goal.plan_versions(),
    )
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Act {
    Revise,
    Start,
    Report,
    LoseAccess,
    Resolve,
    LoseTrack,
    Settle,
    Retry(Retry),
    Evidence,
    Judge,
    Approve,
    ProveWrong,
    HandOver,
    Deliver,
}

/// Work goes forward more often than it fails.
const ACTS: [Act; 30] = {
    use Act::*;
    [
        Revise,
        Start,
        Start,
        Start,
        Start,
        Start,
        Start,
        Start,
        Report,
        Report,
        Report,
        Report,
        Report,
        Report,
        LoseAccess,
        LoseAccess,
        LoseAccess,
        Resolve,
        LoseTrack,
        Settle,
        Settle,
        Retry(lina_goals::sdk::Retry::Automatic),
        Retry(lina_goals::sdk::Retry::Requested),
        Retry(lina_goals::sdk::Retry::Requested),
        Evidence,
        Judge,
        Approve,
        ProveWrong,
        HandOver,
        Deliver,
    ]
};

/// One goal, what it was asked for and the requests it made.
pub struct Case {
    pub goal: Goal,
    pub request: String,
    pub requests: Vec<AccessPrompt>,
}

impl Case {
    pub fn new(random: &mut Random, id: u64) -> Self {
        Self {
            goal: goal(random, id),
            request: "print the guide".into(),
            requests: vec![],
        }
    }

    fn run(&self, random: &mut Random, wanted: fn(&RunState) -> bool) -> Option<RunId> {
        let runs = self.goal.runs().iter();
        // Now and then one that does not fit.
        let any = random.chance(8);
        let fit: Vec<_> = runs.filter(|run| any || wanted(&run.state)).collect();
        random.pick(&fit).map(|run| run.id)
    }

    fn values(&self, random: &mut Random, run: RunId) -> Outputs {
        let live = matches!(
            self.goal.run(run).expect("own run").state,
            RunState::Running | RunState::Unknown
        );
        if !live || random.chance(6) {
            return [("other".into(), TypedOutput::Integer(1))].into();
        }
        outputs(random, &self.goal, run)
    }

    /// Goes on with the work without another failure, as far as it goes without the owner.
    pub fn work_off(&mut self, random: &mut Random) {
        let steps: Vec<_> = self.goal.plan().steps.iter().map(|step| step.id).collect();
        for step in steps {
            if let Ok(run) = self.goal.start(step) {
                let values = outputs(random, &self.goal, run);
                self.goal.report(run, values).expect("running step");
            }
        }
    }

    /// Verifies and accepts the result, if there is one.
    pub fn accept(&mut self) {
        let version = self.goal.plan_version();
        let agent = self.goal.agent().to_owned();
        let proof = Evidence::Verified("check".into());
        let _ = self.goal.record_evidence(version, proof);
        let _ = self.goal.judge(&agent, version, true);
    }

    /// `None` when there was nothing to do it to.
    pub fn act(&mut self, random: &mut Random) -> Option<(Act, Result<(), Error>)> {
        let act = *random.pick(&ACTS)?;
        let steps: Vec<_> = self.goal.plan().steps.iter().map(|step| step.id).collect();
        let version = self.goal.plan_version() - usize::from(random.chance(8));
        let running = |state: &RunState| *state == RunState::Running;
        let proof = match random.below(6) {
            0 => Evidence::Missing,
            1 => Evidence::Unreadable,
            2 => Evidence::Verified(" ".into()),
            _ => Evidence::Verified("check".into()),
        };
        let yes = !random.chance(4);
        let agent = self.goal.agent().to_owned();
        let result = match act {
            Act::Revise => {
                let steps = plan(random, self.goal.plan_versions());
                let request = format!("print it again, {}", random.below(1000));
                let corrected = self.goal.correct_request(&request, steps);
                if corrected.is_ok() {
                    self.request = request;
                }
                corrected
            }
            Act::Start => self.goal.start(*random.pick(&steps)?).map(|_| ()),
            Act::Report => {
                let run = self.run(random, running)?;
                let values = self.values(random, run);
                self.goal.report(run, values)
            }
            Act::LoseAccess => {
                let held = |run: &&Run| {
                    let steps = &self.goal.plan().steps;
                    let step = steps.iter().find(|step| step.id == run.step);
                    running(&run.state) && step.is_some_and(|step| !step.needs.is_empty())
                };
                let run = self.goal.runs().iter().find(held)?.id;
                let access = Access::Login(random.below(2).to_string());
                self.goal.lose_access(run, access)
            }
            Act::Resolve => self.goal.resolve(random.pick(&self.requests)?),
            Act::LoseTrack => {
                let run = self.run(random, running)?;
                self.goal.outcome_unknown(run)
            }
            Act::Settle => {
                let run = self.run(random, |state| *state == RunState::Unknown)?;
                let values = yes.then(|| self.values(random, run));
                self.goal.settle(run, values)
            }
            Act::Retry(by) => self.goal.retry(*random.pick(&steps)?, by),
            Act::Evidence => self.goal.record_evidence(version, proof),
            Act::Judge => self.goal.judge(&agent, version, yes),
            Act::Approve => self.goal.approve("jun", version, yes),
            Act::ProveWrong => {
                let run = self.run(random, |state| matches!(state, RunState::Reported(_)))?;
                self.goal.value_proved_wrong(run, "ok", &proof)
            }
            Act::HandOver => {
                let to = if agent == "lina" { "alex" } else { "lina" };
                let offer = self.goal.offer(&agent, to);
                offer.and_then(|offer| self.goal.accept(to, &offer))
            }
            Act::Deliver => self.goal.record_delivery(version, "venue", proof),
        };
        Some((act, result))
    }
}
