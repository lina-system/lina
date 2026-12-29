// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
//! What an approval button carries through Telegram.

use crate::json::Json;
use crate::offset::replace;
use lina_contract::ApprovalId;
use std::io;
use std::path::PathBuf;

/// Telegram refuses the whole message when a button holds more bytes.
const MAX_DATA: usize = 64;

#[derive(Debug, PartialEq, Eq)]
pub struct Button {
    pub approve: bool,
    pub version: u64,
    pub approval: ApprovalId,
}

/// Approval ids that do not fit in a button. Each is on disk before its button is sent, so a press after a restart
/// still finds it.
#[derive(Clone)]
pub struct LongIds {
    path: PathBuf,
}

impl Button {
    pub fn decision(&self) -> &'static str {
        if self.approve { "approve" } else { "decline" }
    }

    /// `a` and `d` carry the id itself, `A` and `D` the mark of a long one.
    pub fn write(&self, long_ids: &LongIds) -> io::Result<String> {
        let (short, long) = if self.approve { ('a', 'A') } else { ('d', 'D') };
        let data = format!("{short}:{}:{}", self.version, self.approval);
        if data.len() <= MAX_DATA {
            return Ok(data);
        }
        let mark = long_ids.keep(self.approval.as_str())?;
        Ok(format!("{long}:{}:{mark}", self.version))
    }

    pub fn read(data: &str, long_ids: &LongIds) -> Option<Self> {
        let mut fields = data.splitn(3, ':');
        let (approve, long) = match fields.next()? {
            "a" => (true, false),
            "d" => (false, false),
            "A" => (true, true),
            "D" => (false, true),
            _ => return None,
        };
        let version = fields.next()?.parse().ok()?;
        let id = fields.next()?;
        let approval = if long {
            let known = long_ids.load().ok()?;
            ApprovalId::new(known.into_iter().find(|known| mark(known) == id)?)
        } else {
            ApprovalId::new(id)
        };
        Some(Self {
            approve,
            version,
            approval: approval.ok()?,
        })
    }
}

impl LongIds {
    pub fn new(path: PathBuf) -> Self {
        Self { path }
    }

    fn load(&self) -> io::Result<Vec<String>> {
        let text = match std::fs::read_to_string(&self.path) {
            Ok(text) => text,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(error) => return Err(error),
        };
        Json::parse(&text)
            .ok()
            .and_then(|ids| {
                let ids = ids.as_list()?.iter();
                ids.map(|id| id.as_str().map(str::to_owned)).collect()
            })
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "damaged approval ids"))
    }

    fn keep(&self, id: &str) -> io::Result<String> {
        let mark = mark(id);
        let mut ids = self.load()?;
        match ids.iter().find(|known| self::mark(known) == mark) {
            Some(known) if known == id => {}
            Some(_) => return Err(io::Error::other("two approval ids share a mark")),
            None => {
                ids.push(id.to_owned());
                let ids = ids.iter().map(|id| id.as_str().into()).collect();
                replace(&self.path, &Json::List(ids).to_string())?;
            }
        }
        Ok(mark)
    }
}

/// 64-bit FNV-1a. The standard hasher may change between Rust releases, and old buttons must keep working.
/// It only looks up ids the core chose, and `keep` refuses a collision.
fn mark(id: &str) -> String {
    let hash = id.bytes().fold(0xcbf2_9ce4_8422_2325_u64, |hash, byte| {
        (hash ^ u64::from(byte)).wrapping_mul(0x0100_0000_01b3)
    });
    format!("{hash:016x}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_button_of_any_id_fits_and_returns_the_exact_approval() {
        let folder = std::env::temp_dir().join(format!("lina-button-{}", std::process::id()));
        std::fs::create_dir_all(&folder).unwrap();
        let long_ids = LongIds::new(folder.join("ids"));
        for id in ["goal:7:send", &"x".repeat(61), &"승인\n".repeat(200)] {
            for (approve, version) in [(true, 1), (false, u64::MAX)] {
                let button = Button {
                    approve,
                    version,
                    approval: ApprovalId::new(id).unwrap(),
                };
                let data = button.write(&long_ids).unwrap();
                assert!(data.len() <= MAX_DATA, "{data}");
                assert_eq!(Button::read(&data, &long_ids), Some(button));
            }
        }
        for data in [
            "", "a", "a:1", "a:1:", "a:x:id", "b:1:id", "a:-1:id", "A:1:0",
        ] {
            assert_eq!(Button::read(data, &long_ids), None, "{data}");
        }
        std::fs::remove_dir_all(folder).unwrap();
    }
}
