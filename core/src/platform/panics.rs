//! A panic ends the core, and the next start reads in which task (lina#578). Tokio would unwind the one task while the
//! rest keeps answering, so nothing would restart the core or recover the turns it cut off.

use std::fmt;
use std::fs::{self, File};
use std::io::{self, Write as _};
use std::panic::{self, PanicHookInfo};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use tokio::task::JoinHandle;

const FILE: &str = "last-panic.json";

tokio::task_local! {
    static TASK: &'static str;
}

static HOME: OnceLock<PathBuf> = OnceLock::new();
static ENDING: Mutex<()> = Mutex::new(());

/// The panic that ended a core.
#[derive(Clone, Debug, Deserialize, PartialEq, Eq, Serialize)]
pub struct Panicked {
    /// Unix seconds.
    pub at: u64,
    /// The name given to [`spawn`], none for a task without one.
    pub task: Option<String>,
    /// `file:line:column` in the source.
    pub place: String,
    /// The message when the panic carries it as fixed text, as `panic!("no goal is left")` does. One made at run time
    /// can quote what a person wrote, so it goes to standard error only. That of `expect` counts as made at run time.
    pub message: Option<String>,
}

impl fmt::Display for Panicked {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match &self.task {
            Some(task) => write!(f, "a panic in the task \"{task}\"")?,
            None => write!(f, "a panic in a task without a name")?,
        }
        write!(f, " at {}", self.place)?;
        match &self.message {
            Some(message) => write!(f, ": {message}"),
            None => Ok(()),
        }
    }
}

/// Spawns a task under the name a panic in it is recorded with. The name is a literal, so it holds no one's data.
pub fn spawn<F>(task: &'static str, work: F) -> JoinHandle<F::Output>
where
    F: Future<Output: Send + 'static> + Send + 'static,
{
    tokio::spawn(TASK.scope(task, work))
}

/// Makes every panic of this process abort it.
pub fn abort_on_panic() {
    let report = panic::take_hook();
    panic::set_hook(Box::new(move |info| {
        report(info);
        // Held until the abort, so a second panicking thread cannot end the process while the first one writes.
        let _ending = ENDING.lock();
        if let Some(home) = HOME.get()
            && let Err(error) = write(home, &panicked(info))
        {
            eprintln!("lina-core: the panic was not recorded: {error}");
        }
        std::process::abort();
    }));
}

/// Records the panic that ends this process in `home`. Only `serve` calls it: the end of another command is not the
/// end of the core.
pub fn record_in(home: &Path) {
    let _ = HOME.set(home.to_owned());
}

/// The panic that ended the last core of this home. It stays until [`clear`].
pub fn last(home: &Path) -> io::Result<Option<Panicked>> {
    match fs::read(home.join(FILE)) {
        Ok(text) => Ok(Some(serde_json::from_slice(&text)?)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}

/// Forgets the panic [`last`] read, once it is reported.
pub fn clear(home: &Path) -> io::Result<()> {
    fs::remove_file(home.join(FILE))
}

fn panicked(info: &PanicHookInfo<'_>) -> Panicked {
    Panicked {
        at: SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |since| since.as_secs()),
        task: TASK.try_with(|task| (*task).to_owned()).ok(),
        place: info.location().map_or_else(String::new, |at| {
            format!("{}:{}:{}", source(at.file()), at.line(), at.column())
        }),
        message: info
            .payload()
            .downcast_ref::<&'static str>()
            .map(|message| (*message).to_owned()),
    }
}

/// The path of a dependency starts with the home folder of the machine that built the core: only its crate is kept.
fn source(file: &str) -> &str {
    match file.split_once("/registry/src/") {
        Some((_, rest)) => rest.split_once('/').map_or(rest, |(_, path)| path),
        None => file,
    }
}

fn write(home: &Path, panicked: &Panicked) -> io::Result<()> {
    fs::create_dir_all(home)?;
    let partial = home.join(format!("{FILE}.partial"));
    let mut file = File::create(&partial)?;
    file.write_all(&serde_json::to_vec(panicked)?)?;
    file.sync_all()?;
    fs::rename(partial, home.join(FILE))
}

#[cfg(test)]
mod tests {
    use std::env;
    use std::os::unix::process::ExitStatusExt as _;
    use std::process::Command;

    use rustix::process::Signal;

    use super::*;

    const HOME_OF_CHILD: &str = "LINA_TEST_PANIC_HOME";
    const SAID: &str = "LINA_TEST_PANIC_SAID";

    /// Runs the test below again in a process of its own, which panics in a named task and records it in `home`.
    /// Its standard error has to hold `shown`.
    fn panic_apart(home: &Path, said: &str, shown: &str) -> Panicked {
        let child = Command::new(env::current_exe().unwrap())
            .args([
                "--exact",
                "platform::panics::tests::a_panicking_task_ends_the_process_and_is_named",
                "--nocapture",
            ])
            .env(HOME_OF_CHILD, home)
            .env(SAID, said)
            .output()
            .unwrap();
        assert_eq!(child.status.signal(), Some(Signal::ABORT.as_raw()));
        let errors = String::from_utf8_lossy(&child.stderr);
        assert!(errors.contains(shown), "{errors}");
        last(home).unwrap().expect("the panic was recorded")
    }

    #[tokio::test]
    async fn a_panicking_task_ends_the_process_and_is_named() {
        if let Some(home) = env::var_os(HOME_OF_CHILD) {
            abort_on_panic();
            record_in(Path::new(&home));
            let said = env::var(SAID).unwrap();
            let _ = spawn("goal driver", async move {
                assert!(said.is_empty(), "no goal answers {said}");
                panic!("no goal is left");
            })
            .await;
            return;
        }
        let home = env::temp_dir().join(format!("lina-core-panic-{}", std::process::id()));
        let literal = panic_apart(&home, "", "no goal is left");
        assert_eq!(literal.task.as_deref(), Some("goal driver"));
        assert!(
            literal.place.starts_with("core/src/platform/panics.rs:"),
            "{literal:?}"
        );
        assert_eq!(literal.message.as_deref(), Some("no goal is left"));

        // A message made at run time can hold what a person wrote.
        let formatted = panic_apart(
            &home,
            "a private sentence",
            "no goal answers a private sentence",
        );
        assert_eq!((formatted.task, formatted.message), (literal.task, None));

        clear(&home).unwrap();
        assert_eq!(last(&home).unwrap(), None);
        fs::remove_dir_all(&home).unwrap();
    }

    #[test]
    fn the_place_in_a_dependency_does_not_name_the_build_machine() {
        let built =
            "/build/.cargo/registry/src/index.crates.io-0123456789abcdef/image-0.25.10/src/lib.rs";
        assert_eq!(source(built), "image-0.25.10/src/lib.rs");
    }
}
