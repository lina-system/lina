// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
//! Where `getUpdates` goes on. The file moves only after the core has stored an update.

use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

/// Telegram may start update ids over after a week without one, and an old offset would then discard new messages.
/// It keeps an update for only 24 hours, so after this long the offset protects nothing.
const LIFE: Duration = Duration::from_secs(6 * 24 * 60 * 60);

pub struct Offset {
    path: PathBuf,
    bot: i64,
    /// The next update to ask for, and when it was saved in Unix seconds.
    saved: Option<(i64, u64)>,
}

impl Offset {
    /// Unreadable content or another bot's file starts without an offset. Telegram then repeats
    /// what it still holds, and the core takes each repeat once.
    pub fn load(path: &Path, bot: i64) -> io::Result<Self> {
        let saved = match fs::read(path) {
            Ok(bytes) => read(&String::from_utf8_lossy(&bytes), bot),
            Err(error) if error.kind() == io::ErrorKind::NotFound => None,
            Err(error) => return Err(error),
        };
        Ok(Self {
            path: path.to_owned(),
            bot,
            saved,
        })
    }

    pub fn current(&self, now: SystemTime) -> Option<i64> {
        let (next, at) = self.saved?;
        (seconds(now).saturating_sub(at) < LIFE.as_secs()).then_some(next)
    }

    /// Moves past `update` on disk first. After an error the old offset still stands.
    pub fn pass(&mut self, update: i64, now: SystemTime) -> io::Result<()> {
        let (next, at) = (update.saturating_add(1), seconds(now));
        replace(&self.path, &format!("{} {next} {at}\n", self.bot))?;
        self.saved = Some((next, at));
        Ok(())
    }
}

fn read(text: &str, bot: i64) -> Option<(i64, u64)> {
    let mut fields = text.strip_suffix('\n')?.split(' ');
    if fields.next()?.parse() != Ok(bot) {
        return None;
    }
    let saved = (fields.next()?.parse().ok()?, fields.next()?.parse().ok()?);
    fields.next().is_none().then_some(saved)
}

fn seconds(time: SystemTime) -> u64 {
    time.duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

/// `path` with `end` added. Replacing an extension could give two files the same name.
pub fn beside(path: &Path, end: &str) -> PathBuf {
    let mut name = path.as_os_str().to_owned();
    name.push(end);
    name.into()
}

/// Puts `text` in place of the file in one step.
pub fn replace(path: &Path, text: &str) -> io::Result<()> {
    let tmp = beside(path, ".tmp");
    let mut open = OpenOptions::new();
    open.write(true).create(true).truncate(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut open, 0o600);
    let mut file = open.open(&tmp)?;
    file.write_all(text.as_bytes())?;
    file.sync_all()?;
    fs::rename(&tmp, path)?;
    // The rename itself survives a power cut only once the folder is on disk.
    if cfg!(unix) {
        let folder = path.parent().filter(|p| !p.as_os_str().is_empty());
        File::open(folder.unwrap_or(Path::new(".")))?.sync_all()?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_offset_returns_for_its_own_bot_until_update_ids_may_start_over() {
        let folder = std::env::temp_dir().join(format!("lina-offset-{}", std::process::id()));
        fs::create_dir_all(&folder).unwrap();
        let path = folder.join("offset");
        let day = |days: u64| UNIX_EPOCH + Duration::from_secs(days * 24 * 60 * 60);

        let mut offset = Offset::load(&path, 7).unwrap();
        assert_eq!(offset.current(day(100)), None);
        offset.pass(41, day(100)).unwrap();
        let reopened = Offset::load(&path, 7).unwrap();
        assert_eq!(reopened.current(day(101)), Some(42));
        assert_eq!(reopened.current(day(106)), None);
        assert_eq!(Offset::load(&path, 8).unwrap().current(day(101)), None);

        // Ids that started over are lower, and the offset follows them.
        offset.pass(3, day(107)).unwrap();
        assert_eq!(offset.current(day(107)), Some(4));

        fs::write(&path, "7 4").unwrap();
        assert_eq!(Offset::load(&path, 7).unwrap().current(day(107)), None);
        fs::remove_dir_all(folder).unwrap();
    }
}
