// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
//! One attempt in the record of sends. It knows nothing of goals and moves to Psyche (decision 0038).

use lina_permissions::sdk::*;

/// Names one attempt at one act. Every receipt for it carries both, so it counts for this attempt only.
pub(super) struct Dispatch {
    key: ActKey,
    attempt: u32,
}

impl Dispatch {
    pub(super) fn begin(
        outbox: &mut Outbox,
        act: &OutwardAct,
        approval: Option<&ApprovalId>,
        accounts: &dyn Accounts,
    ) -> Result<Self, Blocked> {
        let attempt = outbox.begin(act, approval, accounts)?;
        Ok(Self {
            key: ActKey::of(act),
            attempt: attempt.number,
        })
    }

    pub(super) fn report(&self, outbox: &mut Outbox, report: Report) -> Result<(), ReceiptError> {
        outbox.report(&self.key, self.attempt, report)
    }

    /// Taking the receiver's confirmation again changes nothing and is no error.
    pub(super) fn check(
        &self,
        outbox: &mut Outbox,
        check: &ReceiverCheck,
    ) -> Result<(), ReceiptError> {
        if check.attempt != self.attempt {
            return Err(ReceiptError::OtherAttempt);
        }
        match outbox.check(&self.key, check) {
            // The receiver already confirmed this attempt, but the goal may
            // still need corrected typed outputs for the same receipt.
            Err(ReceiptError::WrongState(ReceiptState::Done))
                if check.finding == Finding::Accepted =>
            {
                Ok(())
            }
            result => result,
        }
    }

    pub(super) fn confirm(&self, outbox: &mut Outbox, by: &Asker) -> Result<(), ReceiptError> {
        outbox.confirm_done(by, &self.key, self.attempt)
    }

    /// Whether the act happened, or `None` while that is not known.
    pub(super) fn went_out(&self, outbox: &Outbox) -> Option<bool> {
        match outbox.receipt(&self.key).expect("recorded attempt").state() {
            ReceiptState::Done => Some(true),
            ReceiptState::Failed => Some(false),
            ReceiptState::Started | ReceiptState::Unknown | ReceiptState::Altered => None,
        }
    }
}
