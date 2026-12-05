//! What the runs of this machine take of it: its slots and its GPUs (docs/design/work-machines.md, Slots and a GPU).

use std::sync::{Arc, OnceLock};

use lina_core::work::{Facts, Gpu};
use rustix::io::Errno;
use rustix::process::{self, Pid};
use tokio::task::AbortHandle;

/// The drive of a batch run. A held run keeps its GPU by itself; this keeps the GPU taken after a stop too, which
/// forgets the run at once while its processes may still be on the GPU.
pub struct Batch {
    pub gpu: u32,
    pub drive: AbortHandle,
    /// The process group the run's tool leads, once the tool started.
    pub group: Arc<OnceLock<Pid>>,
}

impl Batch {
    fn running(&self) -> bool {
        // Only "no such process" says the group is gone: any other answer means something is still there.
        !self.drive.is_finished()
            || self
                .group
                .get()
                .is_some_and(|&group| process::test_kill_process_group(group) != Err(Errno::SRCH))
    }
}

/// The free slots, with the GPU of each held run: a batch run holds `gpu_slots`, any other run 1.
pub fn room(facts: &Facts, held: impl Iterator<Item = Option<u32>>) -> u32 {
    held.fold(facts.slots, |free, gpu| {
        free.saturating_sub(gpu.map_or(1, |_| facts.gpu_slots))
    })
}

/// The indexes of the offered GPUs that are not among `held`, those of the held runs and running proofs, and that no
/// batch drive or its processes are still on. Forgets the drives that are over and whose processes are gone.
pub fn free_gpus(
    offered: &[Gpu],
    held: impl Iterator<Item = u32>,
    batches: &mut Vec<Batch>,
) -> Vec<u32> {
    batches.retain(Batch::running);
    let taken: Vec<u32> = held.chain(batches.iter().map(|batch| batch.gpu)).collect();
    offered
        .iter()
        .map(|gpu| gpu.index)
        .filter(|index| !taken.contains(index))
        .collect()
}

#[cfg(test)]
mod tests {
    use std::iter;
    use std::os::unix::process::CommandExt;
    use std::process::Command;

    use super::*;
    use crate::facts;

    #[test]
    fn a_batch_run_holds_the_machines_gpu_slots_and_room_stops_at_0() {
        let facts = facts::read(4, 3, true, true);
        assert_eq!(room(&facts, [None, None].into_iter()), 2);
        assert_eq!(room(&facts, [Some(0)].into_iter()), 1);
        assert_eq!(room(&facts, [None, Some(0)].into_iter()), 0);
        assert_eq!(room(&facts, [Some(0), Some(1)].into_iter()), 0);
    }

    #[tokio::test]
    async fn a_stopped_runs_gpu_is_free_only_when_its_process_group_is_gone() {
        let offered = [0, 1].map(|index| Gpu {
            index,
            memory: 24564,
        });
        let mut tool = Command::new("sleep")
            .arg("30")
            .process_group(0)
            .spawn()
            .unwrap();
        let group = Pid::from_raw(i32::try_from(tool.id()).unwrap()).unwrap();
        // A stopped run: no longer held, and its drive over.
        let drive = tokio::spawn(async {});
        let mut batches = vec![Batch {
            gpu: 0,
            drive: drive.abort_handle(),
            group: Arc::new(OnceLock::from(group)),
        }];
        drive.await.unwrap();
        let while_alive = free_gpus(&offered, iter::empty(), &mut batches);
        tool.kill().unwrap();
        tool.wait().unwrap();
        assert_eq!(while_alive, [1]);
        assert_eq!(free_gpus(&offered, iter::empty(), &mut batches), [0, 1]);
    }
}
