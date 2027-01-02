// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
//! The approved sends in the ledger that no backup brings back.
//!
//! The journal keeps the sends themselves, and the core decides what follows from both. Each attempt is
//! here twice, under the hash of its content and under its card, and neither names anybody.

use lina_contract::backend::*;
use psyche_system::outlets::commit::Unsure;
use psyche_system::outlets::delivery::{Stage, Standing};

use crate::journal::JournalStore;

/// Stands for a receipt. What the receiver wrote there stays in the journal, where a withdrawal takes it.
const PROVEN: &str = "proven";

/// The card comes first. When the core ends between the two, the act is still free and only the
/// card's ID is used up.
fn ids(keys: SendKeys) -> [String; 2] {
    let act: String = keys.act.iter().map(|byte| format!("{byte:02x}")).collect();
    [format!("card/{}", keys.card), format!("act/{act}")]
}

fn standing(found: Option<Standing>) -> SendStanding {
    found.map(|Standing { attempt, stage }| {
        let state = match stage {
            Stage::Dispatching | Stage::Uncertain => SendState::Out,
            Stage::Delivered(proof) => SendState::Arrived {
                proven: !proof.is_empty(),
            },
            Stage::Planned | Stage::Failed { .. } => SendState::NotSent,
        };
        (attempt, state)
    })
}

fn fault(error: Unsure) -> Fault {
    Fault::new(FaultKind::Transient, error.0)
}

impl SendLedger for JournalStore {
    fn standing(&mut self, keys: SendKeys) -> Result<(SendStanding, SendStanding), Fault> {
        let (database, log) = self.attempts_at_sends()?;
        let [card, act] = ids(keys);
        let found = database.runtime.block_on(async {
            let act = standing(log.standing(&act).await?);
            Ok((act, standing(log.standing(&card).await?)))
        });
        found.map_err(fault)
    }

    fn begin(&mut self, keys: SendKeys, attempt: u32) -> Result<(), Fault> {
        let (database, log) = self.attempts_at_sends()?;
        let done = database.runtime.block_on(async {
            for id in ids(keys) {
                log.begin(&id, attempt).await?;
            }
            Ok(())
        });
        done.map_err(fault)
    }

    fn note(&mut self, keys: SendKeys, attempt: u32, state: SendState) -> Result<(), Fault> {
        let (database, log) = self.attempts_at_sends()?;
        let stage = match state {
            SendState::Out => Stage::Uncertain,
            SendState::Arrived { proven } => {
                Stage::Delivered(if proven { PROVEN } else { "" }.into())
            }
            SendState::NotSent => Stage::Failed { retry_ms: Some(0) },
        };
        let done = database.runtime.block_on(async {
            for id in ids(keys) {
                log.record(&id, attempt, stage.clone()).await?;
            }
            Ok(())
        });
        done.map_err(fault)
    }
}
