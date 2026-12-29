// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
use crate::{LinaCoreService, Work, WorkError};
use lina_goals::sdk::{Error, GoalStatus, Outputs, RunId, RunState};
use lina_permissions::sdk::*;

/// Pairs the exact dispatch with its goal run. Only a successful begin creates one.
pub struct Delivery {
    run: RunId,
    key: ActKey,
    attempt: u32,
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
        let running = work
            .goal
            .run(run)
            .filter(|r| r.state == RunState::Running)
            .ok_or(WorkError::Goal(Error::NotRunning))?;
        if act.task.as_str() != work.task() || act.agent.as_str() != work.executor(running) {
            return Err(WorkError::WrongTask);
        }
        let attempt = self
            .outbox
            .begin(act, approval, accounts)
            .map_err(WorkError::Blocked)?;
        // Reserve this run for exactly one receipt before the host can send.
        // A lost reply or a malformed result must never requeue it.
        work.goal
            .outcome_unknown(run)
            .expect("exclusively borrowed running step");
        Ok(Delivery {
            run,
            key: ActKey::of(act),
            attempt: attempt.number,
        })
    }

    pub fn report_send(
        &mut self,
        work: &mut Work,
        delivery: &Delivery,
        report: Report,
        outputs: Outputs,
    ) -> Result<(), WorkError> {
        delivery.verify_run(work)?;
        self.outbox
            .report(&delivery.key, delivery.attempt, report)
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
        delivery.verify_run(work)?;
        if check.attempt != delivery.attempt {
            return Err(WorkError::Receipt(ReceiptError::OtherAttempt));
        }
        match self.outbox.check(&delivery.key, check) {
            Ok(()) => {}
            // The receiver already confirmed this attempt, but the goal may
            // still need corrected typed outputs for the same receipt.
            Err(ReceiptError::WrongState(ReceiptState::Done))
                if check.finding == Finding::Accepted => {}
            Err(error) => return Err(WorkError::Receipt(error)),
        }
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
        delivery.verify_run(work)?;
        self.outbox
            .confirm_done(by, &delivery.key, delivery.attempt)
            .map_err(WorkError::Receipt)?;
        self.apply_receipt(work, delivery, outputs)
    }

    fn apply_receipt(
        &self,
        work: &mut Work,
        delivery: &Delivery,
        outputs: Outputs,
    ) -> Result<(), WorkError> {
        // A late receipt can still prevent a second send. Never resettle a
        // finished run or apply its outputs to the retry that replaced it.
        if work.goal.status() != GoalStatus::Open
            || !work
                .goal
                .run(delivery.run)
                .is_some_and(|run| run.state == RunState::Unknown)
        {
            return Ok(());
        }
        let receipt = self
            .outbox
            .receipt(&delivery.key)
            .expect("recorded attempt");
        let confirmed = match receipt.state() {
            ReceiptState::Done => Some(outputs),
            ReceiptState::Failed => None,
            ReceiptState::Started | ReceiptState::Unknown | ReceiptState::Altered => {
                return Ok(());
            }
        };
        work.goal
            .settle(delivery.run, confirmed)
            .map_err(WorkError::Goal)
    }
}

impl Delivery {
    fn verify_run(&self, work: &Work) -> Result<(), WorkError> {
        work.goal
            .run(self.run)
            .map(|_| ())
            .ok_or(WorkError::Goal(Error::NotReady))
    }
}
