//! The read-only checks this node makes of machines that run neither a node nor the helper (lina#1020). The core names
//! them from the roster. A check opens one connection, sends nothing and changes nothing.

use std::io::ErrorKind;
use std::sync::Arc;
use std::time::Duration;

use tokio::net::TcpStream;
use tokio::time::{sleep, timeout};

use crate::protocol::{CallError, Core, MachineReport};

const EVERY: Duration = Duration::from_secs(600);
const LIMIT: Duration = Duration::from_secs(10);
/// The port of SSH. A machine that serves none there still answers with a refusal.
const PORT: u16 = 22;

pub async fn run(core: Arc<Core>) {
    loop {
        if let Err(error) = round(&core).await {
            eprintln!("lina-node: machine checks: {error}");
        }
        sleep(EVERY).await;
    }
}

async fn round(core: &Core) -> Result<(), CallError> {
    for machine in core.machines_to_check().await? {
        let report = check(&machine.host, PORT).await;
        if let Err(error) = core.machine_report(&machine.name, &report).await {
            eprintln!("lina-node: check of {}: {error}", machine.name);
        }
    }
    Ok(())
}

async fn check(host: &str, port: u16) -> MachineReport {
    let (ok, line) = match timeout(LIMIT, TcpStream::connect((host, port))).await {
        Ok(Ok(_)) => (true, "It answers on the network".to_owned()),
        // The refusal comes from the machine itself, so it is up.
        Ok(Err(error)) if error.kind() == ErrorKind::ConnectionRefused => {
            (true, "It answers on the network".to_owned())
        }
        Ok(Err(error)) => (false, format!("It could not be reached: {error}")),
        Err(_) => (
            false,
            format!("It did not answer within {} seconds", LIMIT.as_secs()),
        ),
    };
    MachineReport { ok, line }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn a_machine_that_refuses_the_connection_is_up_and_an_unknown_one_is_not() {
        // Nothing serves this port. A port of the test's own would not do: macOS leaves a call to a bound socket that
        // does not listen unanswered, and a process that another test starts can hold a closed listener open.
        const UNSERVED: u16 = 1;
        let answer = TcpStream::connect(("127.0.0.1", UNSERVED)).await;
        assert!(
            matches!(&answer, Err(error) if error.kind() == ErrorKind::ConnectionRefused),
            "this test needs port {UNSERVED} of this machine to refuse: {answer:?}"
        );
        assert!(check("127.0.0.1", UNSERVED).await.ok);
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        assert!(check("127.0.0.1", port).await.ok);
        let gone = check("tablet.invalid", port).await;
        assert!(!gone.ok, "{gone:?}");
    }
}
