// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
//! Joins a send to the goal run it is for. [`ledger`] has the record of the send, and the methods of
//! [`Work`] below check and settle the run. Only [`LinaCoreService`] uses both.

use crate::{LinaCoreService, Work, WorkError};
use lina_goals::sdk::{Error, GoalStatus, Outputs, RunId, RunState};
use lina_permissions::sdk::*;

mod ledger;
use ledger::Dispatch;

/// Pairs the exact dispatch with its goal run. Only a successful begin creates one.
pub struct Delivery {
    run: RunId,
    dispatch: Dispatch,
}

impl LinaCoreService {
    pub fn begin_send(
        &mut self,
        work: &mut Work,
        run: RunId,
        act: &OutwardAct,
        approval: Option<&ApprovalId>,
        accounts: &dyn Accounts,
    ) -> Result<Delivery, WorkError> {
        work.verify_act(run, act)?;
        let dispatch = Dispatch::begin(&mut self.outbox, act, approval, accounts)
            .map_err(WorkError::Blocked)?;
        // Reserve this run for exactly one receipt before the host can send.
        // A lost reply or a malformed result must never requeue it.
        work.goal
            .outcome_unknown(run)
            .expect("exclusively borrowed running step");
        Ok(Delivery { run, dispatch })
    }

    pub fn report_send(
        &mut self,
        work: &mut Work,
        delivery: &Delivery,
        report: Report,
        outputs: Outputs,
    ) -> Result<(), WorkError> {
        work.verify_run(delivery.run)?;
        delivery
            .dispatch
            .report(&mut self.outbox, report)
            .map_err(WorkError::Receipt)?;
        self.apply_receipt(work, delivery, outputs)
    }

    pub fn reconcile(
        &mut self,
        work: &mut Work,
        delivery: &Delivery,
        check: &ReceiverCheck,
        outputs: Outputs,
    ) -> Result<(), WorkError> {
        work.verify_run(delivery.run)?;
        delivery
            .dispatch
            .check(&mut self.outbox, check)
            .map_err(WorkError::Receipt)?;
        self.apply_receipt(work, delivery, outputs)
    }

    /// The owner says that a send with an unknown outcome went out.
    pub fn confirm_send(
        &mut self,
        work: &mut Work,
        delivery: &Delivery,
        by: &Asker,
        outputs: Outputs,
    ) -> Result<(), WorkError> {
        work.verify_run(delivery.run)?;
        delivery
            .dispatch
            .confirm(&mut self.outbox, by)
            .map_err(WorkError::Receipt)?;
        self.apply_receipt(work, delivery, outputs)
    }

    fn apply_receipt(
        &self,
        work: &mut Work,
        delivery: &Delivery,
        outputs: Outputs,
    ) -> Result<(), WorkError> {
        match delivery.dispatch.went_out(&self.outbox) {
            Some(sent) => work.settle_send(delivery.run, sent.then_some(outputs)),
            None => Ok(()),
        }
    }
}

impl Work {
    /// The run is going on, and the act is the one its executor may do for this task.
    fn verify_act(&self, run: RunId, act: &OutwardAct) -> Result<(), WorkError> {
        let running = self
            .goal
            .run(run)
            .filter(|r| r.state == RunState::Running)
            .ok_or(WorkError::Goal(Error::NotRunning))?;
        if act.task.as_str() != self.task() || act.agent.as_str() != self.executor(running) {
            return Err(WorkError::WrongTask);
        }
        Ok(())
    }

    fn verify_run(&self, run: RunId) -> Result<(), WorkError> {
        self.goal
            .run(run)
            .map(|_| ())
            .ok_or(WorkError::Goal(Error::NotReady))
    }

    /// `confirmed` has the outputs of a send that went out.
    fn settle_send(&mut self, run: RunId, confirmed: Option<Outputs>) -> Result<(), WorkError> {
        // A late receipt can still prevent a second send. Never resettle a
        // finished run or apply its outputs to the retry that replaced it.
        if self.goal.status() != GoalStatus::Open
            || !self
                .goal
                .run(run)
                .is_some_and(|run| run.state == RunState::Unknown)
        {
            return Ok(());
        }
        self.goal.settle(run, confirmed).map_err(WorkError::Goal)
    }
}
