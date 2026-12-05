//! The pinned open of read_file on macOS, and the refusal test every unix runs against its own open.

#[cfg(target_os = "macos")]
use super::{File, Grant, Identity, Value, changed};

#[cfg(target_os = "macos")]
pub(super) fn open_granted(grant: &Grant) -> Result<File, Value> {
    use std::fs::{self, Metadata};
    use std::io;

    use rustix::fs::{Mode, OFlags, open};
    use rustix::io::Errno;
    use serde_json::json;

    // macOS has no O_PATH and a plain open runs a device's driver, so the type is checked by path
    // before any open. O_NONBLOCK opens a FIFO swapped in after that check at once instead of
    // waiting for a writer. O_NOFOLLOW_ANY refuses a symlink in any component, so the descriptor
    // is the file at the canonical path; F_GETPATH cannot say that, it names whichever hard link
    // any process looked up last.
    let same = |st: io::Result<Metadata>| {
        st.is_ok_and(|st| st.is_file() && Identity::of(&st) == grant.identity)
    };
    if !same(fs::symlink_metadata(&grant.resolved)) {
        return Err(changed());
    }
    let file = File::from(
        open(
            &grant.resolved,
            OFlags::RDONLY | OFlags::NOFOLLOW_ANY | OFlags::NONBLOCK | OFlags::CLOEXEC,
            Mode::empty(),
        )
        .map_err(|error| {
            if error == Errno::LOOP {
                changed()
            } else {
                json!({"error":"Failed to open authorized file."})
            }
        })?,
    );
    if !same(file.metadata()) {
        return Err(changed());
    }
    Ok(file)
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::os::unix::fs::symlink;
    use std::process::Command;
    use std::sync::mpsc;
    use std::thread;
    use std::time::Duration;

    use super::super::{changed, read_page};
    use crate::tools::file_policy::{self, Grant};

    const TEXT: &str = "granted text\n";

    #[test]
    fn a_file_swapped_after_its_grant_is_refused_at_once() {
        let dir =
            std::env::temp_dir().join(format!("lina-core-pin-{}", uuid::Uuid::new_v4().simple()));
        fs::create_dir_all(&dir).unwrap();
        let swaps: [(_, fn(&mut Grant)); 4] = [
            ("a file renamed over it", |grant| {
                let other = grant.resolved.with_extension("other");
                fs::write(&other, TEXT).unwrap();
                fs::rename(other, &grant.resolved).unwrap();
            }),
            ("a symlink to a file", |grant| {
                let target = grant.resolved.with_extension("target");
                fs::write(&target, TEXT).unwrap();
                fs::remove_file(&grant.resolved).unwrap();
                symlink(target, &grant.resolved).unwrap();
            }),
            ("a FIFO with no writer", |grant| {
                fs::remove_file(&grant.resolved).unwrap();
                let made = Command::new("mkfifo")
                    .arg(&grant.resolved)
                    .status()
                    .unwrap();
                assert!(made.success());
            }),
            ("a device", |grant| grant.resolved = "/dev/null".into()),
        ];
        for (i, (name, swap)) in swaps.into_iter().enumerate() {
            let path = dir.join(i.to_string());
            fs::write(&path, TEXT).unwrap();
            let mut grant = file_policy::authorize(path.to_str().unwrap(), None, &dir).unwrap();
            let (page, _) = read_page(&grant, 1, 1).unwrap();
            assert!(page["content"].as_str().unwrap().contains("granted text"));

            swap(&mut grant);
            let (sender, receiver) = mpsc::channel();
            thread::spawn(move || sender.send(read_page(&grant, 1, 1)));
            let read = receiver
                .recv_timeout(Duration::from_secs(10))
                .unwrap_or_else(|error| panic!("{name}: no answer ({error})"));

            assert_eq!(read, Err(changed()), "{name}");
        }
        fs::remove_dir_all(dir).unwrap();
    }
}
