// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
//! The settings file of `lina-core up` (`apps/lina-core/README.md`).

use std::fs;
use std::net::ToSocketAddrs;
use std::path::{self, Path, PathBuf};
use std::time::Duration;

use lina_api::Collector;
use lina_channels::sdk::{Exclusion, PluginCommand, RoomId, RoomKey, SourceId};

pub const LISTEN: &str = "127.0.0.1:7420";
/// The settings that may stand in one section more than once.
const REPEATABLE: [&str; 3] = ["arg", "env", "exclude_room"];
/// LINA Helper answers within a minute, also when it cannot read. A batch waits a little longer.
const BATCH_SECONDS: u64 = 90;
const PASS_SECONDS: u64 = 600;
const EVERY_SECONDS: u64 = 60;
const MOST_SECONDS: u64 = 24 * 60 * 60;

/// Why real mail needs a permission of its own.
pub const FORGETS: &str = "The local demo forgets at exit what it sent, so the same mail could go out twice after a restart";

/// Every path in it is absolute.
pub struct Config {
    pub listen: String,
    pub token_file: PathBuf,
    pub telegram: Option<Telegram>,
    pub collectors: Vec<Collector>,
    pub excluded: Vec<Exclusion>,
    /// The account file of `lina-mail`, once the config allows a trial with real mail.
    pub mail: Option<PathBuf>,
}

pub struct Telegram {
    pub program: PathBuf,
    pub bot_token_file: PathBuf,
    pub owner: i64,
    pub offset_file: PathBuf,
    pub language: Option<String>,
    pub utc_offset: Option<String>,
    pub bot_api: Option<String>,
}

struct Setting<'a> {
    name: &'a str,
    value: &'a str,
    line: usize,
}

/// `[kind id]` and the settings below it. The settings before the first section have no kind.
struct Section<'a> {
    file: &'a Path,
    folder: &'a Path,
    kind: &'a str,
    id: &'a str,
    line: usize,
    settings: Vec<Setting<'a>>,
}

impl Config {
    pub fn read(file: &Path) -> Result<Self, String> {
        let unreadable = |error| format!("cannot read {}: {error}", file.display());
        let text = fs::read_to_string(file).map_err(unreadable)?;
        let absolute = path::absolute(file).map_err(unreadable)?;
        let folder = absolute.parent().unwrap_or(&absolute);

        let mut sections = parse(file, folder, &text)?.into_iter();
        let top = sections.next().expect("the settings before a section");
        top.expect(&["listen", "token_file"])?;
        let mut config = Self {
            listen: top.text("listen").unwrap_or_else(|| LISTEN.into()),
            token_file: top.path("token_file")?,
            telegram: None,
            collectors: vec![],
            excluded: vec![],
            mail: None,
        };
        for section in sections {
            match (section.kind, section.id) {
                ("telegram", "") => config.telegram = Some(Telegram::read(&section)?),
                ("mail", "") => config.mail = Some(mail(&section)?),
                ("collector", id) if !id.is_empty() => {
                    let source = SourceId::new(id)
                        .map_err(|error| section.error(section.line, &error.to_string()))?;
                    for room in section.all("exclude_room") {
                        let room = RoomId::new(room.value)
                            .map_err(|error| section.error(room.line, &error.to_string()))?;
                        let room = RoomKey::new(source.clone(), room);
                        config.excluded.push(Exclusion::Room(room));
                    }
                    config.collectors.push(collector(&section, source)?);
                }
                _ => {
                    let known = "the sections are [telegram], [mail] and [collector SOURCE]";
                    return Err(section.error(section.line, known));
                }
            }
        }
        Ok(config)
    }
}

impl Telegram {
    /// Checks what would otherwise only show as a bridge that ends again and again.
    fn read(section: &Section) -> Result<Self, String> {
        section.expect(&[
            "program",
            "bot_token_file",
            "owner",
            "offset_file",
            "language",
            "utc_offset",
            "bot_api",
        ])?;
        let checked = |name, right: fn(&str) -> bool, wrong| match section.get(name) {
            Some(setting) if !right(setting.value) => Err(section.error(setting.line, wrong)),
            given => Ok(given.map(|setting| setting.value.to_owned())),
        };
        let owner = section.required("owner")?;
        Ok(Self {
            program: match section.get("program") {
                Some(program) => section.folder.join(program.value),
                None => std::env::current_exe()
                    .map_err(|error| format!("cannot find the program lina-telegram: {error}"))?
                    .with_file_name("lina-telegram"),
            },
            bot_token_file: section.path("bot_token_file")?,
            owner: owner
                .value
                .parse()
                .ok()
                .filter(|id| *id > 0)
                .ok_or_else(|| section.error(owner.line, "the owner is a Telegram user id"))?,
            offset_file: section.path("offset_file")?,
            language: checked(
                "language",
                |text| ["ko", "en"].contains(&text),
                "the language is ko or en",
            )?,
            utc_offset: checked("utc_offset", is_offset, "the UTC offset looks like +09:00")?,
            bot_api: checked(
                "bot_api",
                is_bot_api,
                "bot_api is an https:// address, or an http:// address on this machine",
            )?,
        })
    }
}

/// Over plain HTTP the bot's token must not leave this machine.
fn is_bot_api(url: &str) -> bool {
    let (rest, port, local) = match (url.strip_prefix("https://"), url.strip_prefix("http://")) {
        (Some(rest), _) => (rest, 443, false),
        (_, Some(rest)) => (rest, 80, true),
        _ => return false,
    };
    let host = rest.split('/').next().unwrap_or_default();
    if host.is_empty() || rest.contains(|c: char| c.is_whitespace() || "@?#".contains(c)) {
        return false;
    }
    let has_port = host
        .rsplit_once(':')
        .is_some_and(|(_, port)| port.parse::<u16>().is_ok());
    let target = if has_port {
        host.to_owned()
    } else {
        format!("{host}:{port}")
    };
    !local
        || target.to_socket_addrs().is_ok_and(|found| {
            let found: Vec<_> = found.collect();
            !found.is_empty() && found.iter().all(|address| address.ip().is_loopback())
        })
}

fn is_offset(text: &str) -> bool {
    let minutes = || {
        let (hours, minutes) = text.strip_prefix(['+', '-'])?.split_once(':')?;
        let number = |digits: &str| {
            let plain = digits.len() == 2 && digits.bytes().all(|byte| byte.is_ascii_digit());
            plain.then(|| digits.parse::<u32>().ok())?
        };
        let (hours, minutes) = (number(hours)?, number(minutes)?);
        (minutes < 60).then_some(hours * 60 + minutes)
    };
    minutes().is_some_and(|minutes| minutes <= 14 * 60)
}

/// The path of the account file.
fn mail(section: &Section) -> Result<PathBuf, String> {
    section.expect(&["account_file", "trial"])?;
    let (line, wrong) = match section.get("trial") {
        Some(trial) if trial.value == "allow" => return section.path("account_file"),
        Some(trial) => (trial.line, "trial can only be allow"),
        None => (section.line, "real mail needs trial = allow"),
    };
    Err(section.error(line, &format!("{wrong}. {FORGETS}")))
}

fn collector(section: &Section, source: SourceId) -> Result<Collector, String> {
    section.expect(&[
        "program",
        "arg",
        "env",
        "every_seconds",
        "batch_seconds",
        "pass_seconds",
        "exclude_room",
    ])?;
    let pass_env = section.all("env").map(|variable| {
        if variable.value.contains('=') {
            return Err(section.error(variable.line, "env takes only the name of a variable"));
        }
        Ok(variable.value.to_owned())
    });
    let command = PluginCommand {
        program: section.path("program")?,
        args: section.all("arg").map(|arg| arg.value.into()).collect(),
        pass_env: pass_env.collect::<Result<_, _>>()?,
        timeout: section.seconds("batch_seconds", BATCH_SECONDS)?,
    };
    let limit = section.seconds("pass_seconds", PASS_SECONDS)?;
    if command.timeout > limit {
        let wrong = "batch_seconds is longer than pass_seconds";
        return Err(section.error(section.line, wrong));
    }
    Ok(Collector {
        source,
        command,
        every: section.seconds("every_seconds", EVERY_SECONDS)?,
        limit,
    })
}

fn parse<'a>(file: &'a Path, folder: &'a Path, text: &'a str) -> Result<Vec<Section<'a>>, String> {
    let section = |kind, id, line| Section {
        file,
        folder,
        kind,
        id,
        line,
        settings: vec![],
    };
    let mut sections = vec![section("", "", 1)];
    for (index, text) in text.lines().enumerate() {
        let (text, line) = (text.trim(), index + 1);
        if text.is_empty() || text.starts_with('#') {
            continue;
        }
        if let Some(title) = text.strip_prefix('[') {
            let title = title.strip_suffix(']').map(str::trim);
            let title = title.ok_or_else(|| error(file, line, "a section ends with ]"))?;
            let (kind, id) = title.split_once(char::is_whitespace).unwrap_or((title, ""));
            let id = id.trim();
            if sections
                .iter()
                .any(|other| (other.kind, other.id) == (kind, id))
            {
                return Err(error(file, line, &format!("repeated section [{title}]")));
            }
            sections.push(section(kind, id, line));
            continue;
        }
        let (name, value) = text
            .split_once('=')
            .ok_or_else(|| error(file, line, "expected name = value"))?;
        let (name, value) = (name.trim(), value.trim());
        if value.is_empty() {
            return Err(error(file, line, &format!("{name} has no value")));
        }
        let current = sections.last_mut().expect("the first section");
        current.settings.push(Setting { name, value, line });
    }
    Ok(sections)
}

fn error(file: &Path, line: usize, wrong: &str) -> String {
    format!("{}:{line}: {wrong}", file.display())
}

impl<'a> Section<'a> {
    fn error(&self, line: usize, wrong: &str) -> String {
        error(self.file, line, wrong)
    }

    /// Refuses other names, and a second value for one that takes only one.
    fn expect(&self, names: &[&str]) -> Result<(), String> {
        for (index, Setting { name, line, .. }) in self.settings.iter().enumerate() {
            if !names.contains(name) {
                return Err(self.error(*line, &format!("unknown setting {name}")));
            }
            let before = &self.settings[..index];
            if !REPEATABLE.contains(name) && before.iter().any(|other| other.name == *name) {
                return Err(self.error(*line, &format!("repeated setting {name}")));
            }
        }
        Ok(())
    }

    fn all(&self, name: &str) -> impl Iterator<Item = &Setting<'a>> {
        self.settings
            .iter()
            .filter(move |setting| setting.name == name)
    }

    fn get(&self, name: &str) -> Option<&Setting<'a>> {
        self.all(name).next()
    }

    fn text(&self, name: &str) -> Option<String> {
        self.get(name).map(|setting| setting.value.to_owned())
    }

    fn required(&self, name: &str) -> Result<&Setting<'a>, String> {
        self.get(name)
            .ok_or_else(|| self.error(self.line, &format!("missing {name}")))
    }

    fn path(&self, name: &str) -> Result<PathBuf, String> {
        Ok(self.folder.join(self.required(name)?.value))
    }

    fn seconds(&self, name: &str, default: u64) -> Result<Duration, String> {
        let Some(setting) = self.get(name) else {
            return Ok(Duration::from_secs(default));
        };
        let seconds = setting.value.parse().ok();
        seconds
            .filter(|seconds| (1..=MOST_SECONDS).contains(seconds))
            .map(Duration::from_secs)
            .ok_or_else(|| {
                let wrong = format!("{name} is a number from 1 to {MOST_SECONDS}");
                self.error(setting.line, &wrong)
            })
    }
}
