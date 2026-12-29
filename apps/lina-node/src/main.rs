// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
//! Worker node using the shared core protocol.

#[cfg(unix)]
mod client;
#[cfg(unix)]
mod digest;
#[cfg(unix)]
mod http;
#[cfg(unix)]
mod json;
#[cfg(unix)]
mod spool;

use lina_contract::{
    NodeId, RunId,
    node::{Claim, ExecutionSlot, NodeRuns, SlotKind},
};
use lina_node::WorkerNode;

fn self_check() -> Result<(), &'static str> {
    let mut core = NodeRuns::default();
    let claim = Claim {
        node: NodeId::new("offline").unwrap(),
        run: RunId::new("check").unwrap(),
        claim_hash: [0; 32],
    };
    let slot = ExecutionSlot::new(SlotKind::General, 64, 1).unwrap();
    let mut node = WorkerNode::new(claim.node.clone(), vec![slot]);
    node.claim(&mut core, claim.clone(), 0, slot)
        .map_err(|_| "claim failed")?;
    node.finish(&claim, b"ok")
        .map_err(|_| "could not queue result")?;
    if node.reconnect(&mut core) != Ok(1)
        || node.reconnect(&mut core) != Ok(0)
        || core.result(&claim.run) != Some(b"ok".as_slice())
    {
        return Err("node report check failed");
    }
    println!("lina-node self-check passed (offline)");
    Ok(())
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    if std::env::args_os().skip(1).eq(["--self-check"]) {
        return Ok(self_check()?);
    }
    #[cfg(unix)]
    if std::env::args_os().nth(1).as_deref() == Some(std::ffi::OsStr::new("--supervise")) {
        let program = std::env::args_os().nth(2).ok_or("missing worker")?;
        std::process::exit(client::supervise(&program)?);
    }
    #[cfg(unix)]
    if std::env::args_os().nth(1).as_deref() == Some(std::ffi::OsStr::new("--serve")) {
        return Ok(client::serve(
            &std::env::args().skip(2).collect::<Vec<_>>(),
        )?);
    }
    Err("lina-node is not connected. Use --serve ADDR NODE DIR TOOL EXECUTABLE [--result] or --self-check".into())
}
