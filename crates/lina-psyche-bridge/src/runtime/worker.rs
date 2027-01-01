// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
//! `psyche-worker` runs the tools of a session. A wrong one is found here and not with the first
//! tool that a reply needs.

use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::mpsc;
use std::thread;
use std::time::Duration;

use lina_contract::backend::Fault;
use psyche_system::kit::hands::{Unbound, checked_worker};
use psyche_system::tools::catalog::WORKER_HELLO;

use crate::PSYCHE_VERSION;
use crate::database::down;

const WAIT: Duration = Duration::from_secs(5);

/// `work` is the folder of the tools and `private` one they must not reach. The program may lie in
/// `work`, where Psyche keeps the tools from changing it.
pub(super) fn check(program: &Path, work: &Path, private: &Path) -> Result<PathBuf, Fault> {
    // Only the name, because errors must not show where the owner keeps things.
    let named = program.file_name().unwrap_or_default().display();
    let install = format!(
        "build it with `scripts/dev/up-local.sh --build-only` in LINA's sources, or name the program of Psyche \
         {PSYCHE_VERSION}"
    );
    let program = checked_worker(program, work, private).map_err(|unbound| {
        down(match unbound {
            Unbound::Missing => {
                format!("there is no psyche-worker {named} where the settings name it; {install}")
            }
            Unbound::NotExecutable => format!("the psyche-worker {named} is not a program"),
            Unbound::Exposed => {
                "the folder of the tools lies inside the one with the conversations".into()
            }
            Unbound::Io(error) => format!("cannot check the psyche-worker {named}: {error}"),
        })
    })?;
    if greeting(&program).as_deref() != Some(WORKER_HELLO) {
        return Err(down(format!(
            "the program {named} is not the psyche-worker of Psyche {PSYCHE_VERSION}; {install}"
        )));
    }
    Ok(program)
}

/// What the program says first. It ends when its input does, without having done anything.
fn greeting(program: &Path) -> Option<Vec<u8>> {
    let mut child = Command::new(program)
        .arg("--handshake")
        .env_clear()
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .ok()?;
    let mut stderr = child.stderr.take()?;
    let (sender, greeting) = mpsc::channel();
    thread::spawn(move || {
        let mut text = vec![0; WORKER_HELLO.len()];
        let read = stderr.read_exact(&mut text);
        let _ = sender.send(read.ok().map(|()| text));
    });
    let greeting = greeting.recv_timeout(WAIT).ok().flatten();
    let _ = child.kill();
    let _ = child.wait();
    greeting
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::os::unix::fs::PermissionsExt;

    use super::*;

    #[test]
    fn only_the_worker_of_this_psyche_is_taken() {
        let folder = tempfile::tempdir().unwrap();
        // As the runtime names them. On macOS the way to it has a link.
        let path = folder.path().canonicalize().unwrap();
        let (work, private) = (path.join("work"), path.join("private"));
        fs::create_dir(&work).unwrap();
        fs::create_dir(&private).unwrap();
        let program = folder.path().join("psyche-worker");
        let refused = |program: &Path| check(program, &work, &private).unwrap_err().message;
        assert!(refused(&program).contains("there is no psyche-worker"));

        let write = |path: &Path, version: &str| {
            // Linux refuses to start a program while a process that began meanwhile still has it
            // open for writing, so another one writes it.
            let script = format!("#!/bin/sh\necho 'psyche-worker/2 {version}' >&2\n");
            let mut write = Command::new("/bin/sh");
            write.args(["-c", "printf %s \"$1\" > \"$2\"", "sh", &script]);
            assert!(write.arg(path).status().unwrap().success());
        };
        write(&program, PSYCHE_VERSION);
        assert!(refused(&program).contains("is not a program"));
        let run = fs::Permissions::from_mode(0o755);
        fs::set_permissions(&program, run.clone()).unwrap();
        assert_eq!(
            check(&program, &work, &private).unwrap(),
            program.canonicalize().unwrap()
        );
        write(&program, "0.0.0");
        assert!(refused(&program).contains(PSYCHE_VERSION));

        let inside = work.join("psyche-worker");
        write(&inside, PSYCHE_VERSION);
        fs::set_permissions(&inside, run).unwrap();
        write(&program, PSYCHE_VERSION);
        assert_eq!(check(&inside, &work, &private).unwrap(), inside);
        let error = check(&program, &private, &path).unwrap_err();
        assert!(
            error
                .message
                .contains("inside the one with the conversations")
        );
    }
}
