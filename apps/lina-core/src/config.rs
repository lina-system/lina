// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
//! The settings file of `lina-core up` and of the local demo (`apps/lina-core/README.md`).

use std::fs;
use std::net::{IpAddr, Ipv4Addr, ToSocketAddrs};
use std::ops::RangeInclusive;
use std::path::{self, Path, PathBuf};
use std::time::Duration;

use lina_api::Collector;
use lina_channels::sdk::{Exclusion, PluginCommand, RoomId, RoomKey, SourceId};

use crate::token::name;

/// The demo has an address of its own, so that it never answers in place of the real core.
pub const DEMO_LISTEN: &str = "127.0.0.1:7420";
const LISTEN: &str = "127.0.0.1:7430";
/// The settings that may stand in one section more than once.
const REPEATABLE: [&str; 4] = ["arg", "env", "exclude_room", "tool"];
/// LINA Helper answers within a minute, also when it cannot read. A batch waits a little longer.
const BATCH_SECONDS: u64 = 90;
const PASS_SECONDS: u64 = 600;
const EVERY_SECONDS: u64 = 60;
const MOST_SECONDS: u64 = 24 * 60 * 60;
/// What the model writes and thinks for one answer.
const MAX_OUTPUT: u64 = 16_000;

/// Why real mail needs a permission of its own.
pub const FORGETS: &str = "The local demo forgets at exit what it sent, so the same mail could go out twice after a restart";

/// Every path in it is absolute.
pub struct Config {
    pub listen: String,
    pub token_file: PathBuf,
    pub telegram: Option<Telegram>,
    pub collectors: Vec<Collector>,
    pub excluded: Vec<Exclusion>,
    /// The account file of `lina-mail`.
    pub mail: Option<PathBuf>,
}

/// What only the real core needs.
pub struct Core {
    /// The folder of everything that has to outlive the process.
    pub data: PathBuf,
    /// The folder of the ledger of sends, which a restored backup must leave as it is.
    pub ledger: PathBuf,
    /// The folder `agents/product`.
    pub product: PathBuf,
    pub postgres: Postgres,
    pub model: Model,
    pub worker: PathBuf,
    pub browser: Browser,
    pub workers: Option<Workers>,
    /// How long no further message may come before a reply begins.
    pub quiet: Duration,
    /// How long after the first message it begins at the latest.
    pub quiet_limit: Duration,
}

/// Without a program the core looks for one when the agent first needs it.
#[derive(Default)]
pub struct Browser {
    pub program: Option<PathBuf>,
    pub args: Vec<String>,
}

/// Other machines that work for this core.
pub struct Workers {
    pub listen: String,
    /// Each one that joins gets work for one of them.
    pub tools: Vec<String>,
}

pub enum Postgres {
    Local {
        programs: Option<PathBuf>,
        folder: PathBuf,
    },
    Server {
        url_file: PathBuf,
        password_file: PathBuf,
    },
}

pub struct Model {
    pub url: String,
    pub protocol: String,
    pub name: String,
    pub key: Key,
    pub effort: String,
    pub max_output: u32,
    pub context: Option<u64>,
}

pub enum Key {
    File(PathBuf),
    /// The name of a variable.
    Env(String),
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

const REAL: [&str; 5] = ["postgres", "model", "worker", "browser", "workers"];

impl Config {
    /// For `lina-core --local-demo --config FILE`.
    pub fn demo(file: &Path) -> Result<Self, String> {
        read(file, |top, sections| {
            let real = sections.iter().find(|section| REAL.contains(&section.kind));
            let real = real.map(|section| (section.line, section.kind));
            let kept = ["data", "ledger"].into_iter();
            let kept = kept
                .filter_map(|name| Some((top.get(name)?.line, name)))
                .next();
            if let Some((line, name)) = kept.or(real) {
                let wrong = format!(
                    "{name} is for `lina-core up`. The local demo has no model and forgets everything"
                );
                return Err(top.error(line, &wrong));
            }
            top.expect(&["listen", "token_file"])?;
            let listen = top.text("listen").unwrap_or_else(|| DEMO_LISTEN.into());
            Self::common(listen, top.path("token_file")?, &sections, true)
        })
    }

    /// For `lina-core up --config FILE`.
    pub fn core(file: &Path) -> Result<(Self, Core), String> {
        read(file, |top, sections| {
            top.expect(&[
                "listen",
                "token_file",
                "data",
                "ledger",
                "product",
                "quiet_seconds",
                "quiet_limit_seconds",
            ])?;
            if top.get("data").is_none() {
                let wrong = "missing data, the folder that LINA keeps everything in. The demo without a model is `lina-core --local-demo --config FILE`";
                return Err(top.error(top.line, wrong));
            }
            let data = top.path("data")?;
            let (real, common): (Vec<_>, Vec<_>) = sections
                .into_iter()
                .partition(|section| REAL.contains(&section.kind) && section.id.is_empty());
            let section = |kind| real.iter().find(|section| section.kind == kind);
            let model = section("model").ok_or_else(|| {
                top.error(
                    top.line,
                    "there is no [model] section, and LINA cannot answer without a model",
                )
            })?;
            let usual = lina_api::Config::default();
            let postgres = match section("postgres") {
                Some(section) => Postgres::read(section, &data)?,
                None => Postgres::Local {
                    programs: None,
                    folder: data.join("pg"),
                },
            };
            let core = Core {
                ledger: ledger(top, &data, &postgres)?,
                quiet: top.seconds("quiet_seconds", usual.quiet.as_secs())?,
                quiet_limit: top.seconds("quiet_limit_seconds", usual.quiet_limit.as_secs())?,
                product: match top.get("product") {
                    Some(product) => top.folder.join(product.value),
                    None => beside_core("agents/product")?,
                },
                postgres,
                model: Model::read(model)?,
                worker: match section("worker") {
                    Some(section) => {
                        section.expect(&["program"])?;
                        section.path("program")?
                    }
                    None => beside_core("psyche-worker")?,
                },
                browser: section("browser")
                    .map(|section| Browser::read(section))
                    .transpose()?
                    .unwrap_or_default(),
                workers: section("workers")
                    .map(|section| Workers::read(section))
                    .transpose()?,
                data,
            };
            let token_file = match top.get("token_file") {
                Some(file) => top.folder.join(file.value),
                None => core.data.join("token"),
            };
            let listen = top.text("listen").unwrap_or_else(|| LISTEN.into());
            Ok((Self::common(listen, token_file, &common, false)?, core))
        })
    }

    fn common(
        listen: String,
        token_file: PathBuf,
        sections: &[Section],
        demo: bool,
    ) -> Result<Self, String> {
        let mut config = Self {
            listen,
            token_file,
            telegram: None,
            collectors: vec![],
            excluded: vec![],
            mail: None,
        };
        for section in sections {
            match (section.kind, section.id) {
                ("telegram", "") => config.telegram = Some(Telegram::read(section)?),
                ("mail", "") => config.mail = Some(mail(section, demo)?),
                ("collector", id) if !id.is_empty() => {
                    let source = SourceId::new(id)
                        .map_err(|error| section.error(section.line, &error.to_string()))?;
                    for room in section.all("exclude_room") {
                        let room = RoomId::new(room.value)
                            .map_err(|error| section.error(room.line, &error.to_string()))?;
                        let room = RoomKey::new(source.clone(), room);
                        config.excluded.push(Exclusion::Room(room));
                    }
                    config.collectors.push(collector(section, source)?);
                }
                _ => {
                    let known = if demo {
                        "the sections are [telegram], [mail] and [collector SOURCE]"
                    } else {
                        "the sections are [model], [postgres], [worker], [browser], [workers], [telegram], [mail] and [collector SOURCE]"
                    };
                    return Err(section.error(section.line, known));
                }
            }
        }
        Ok(config)
    }
}

/// Hands over the settings before the first section, and the sections.
fn read<T>(
    file: &Path,
    build: impl FnOnce(&Section, Vec<Section>) -> Result<T, String>,
) -> Result<T, String> {
    let unreadable = |error| format!("cannot read {}: {error}", name(file));
    let text = fs::read_to_string(file).map_err(unreadable)?;
    let absolute = path::absolute(file).map_err(unreadable)?;
    let folder = absolute.parent().unwrap_or(&absolute);
    let mut sections = parse(file, folder, &text)?;
    let top = sections.remove(0);
    build(&top, sections)
}

/// Beside the data folder unless the settings say otherwise. Inside of what is restored from a backup it
/// would forget what was sent since.
fn ledger(top: &Section, data: &Path, postgres: &Postgres) -> Result<PathBuf, String> {
    let given = top.get("ledger");
    let folder = match given {
        Some(folder) => top.folder.join(folder.value),
        None => {
            let data = resolved(data);
            let mut name = data.file_name().unwrap_or_default().to_owned();
            name.push("-ledger");
            data.with_file_name(name)
        }
    };
    let mut restored = vec![data];
    if let Postgres::Local { folder, .. } = postgres {
        restored.push(folder);
    }
    let place = resolved(&folder);
    if restored
        .iter()
        .any(|folder| place.starts_with(resolved(folder)))
    {
        let line = given
            .or(top.get("data"))
            .map_or(top.line, |setting| setting.line);
        let wrong = "ledger lies in the folder of the data or of the database. A backup that brings them back must not bring it back";
        return Err(top.error(line, wrong));
    }
    Ok(folder)
}

/// Without links and `..`, also when the end of the path, or what a link points to, does not exist yet.
fn resolved(path: &Path) -> PathBuf {
    let parts = |path: &Path| -> Vec<PathBuf> {
        let parts = path.components().rev();
        parts.map(|part| part.as_os_str().into()).collect()
    };
    let mut whole = PathBuf::new();
    let mut rest = parts(path);
    // As many as Linux follows, so links in a circle end.
    let mut links = 40;
    while let Some(part) = rest.pop() {
        if part.as_os_str() == ".." {
            whole.pop();
            continue;
        }
        let next = whole.join(part);
        if let Ok(real) = next.canonicalize() {
            whole = real;
        } else if let Some(target) = fs::read_link(&next).ok().filter(|_| links > 0) {
            links -= 1;
            rest.extend(parts(&target));
        } else {
            whole = next;
        }
    }
    whole
}

fn beside_core(name: &str) -> Result<PathBuf, String> {
    let program = std::env::current_exe();
    let program = program.map_err(|error| format!("cannot find {name}: {error}"))?;
    Ok(program.with_file_name(name))
}

impl Postgres {
    fn read(section: &Section, data: &Path) -> Result<Self, String> {
        section.expect(&["programs", "folder", "url_file", "password_file"])?;
        let path = |name| {
            let setting = section.get(name);
            setting.map(|setting| section.folder.join(setting.value))
        };
        if section.get("url_file").is_none() && section.get("password_file").is_none() {
            return Ok(Self::Local {
                programs: path("programs"),
                folder: path("folder").unwrap_or_else(|| data.join("pg")),
            });
        }
        if let Some(local) = section.get("programs").or(section.get("folder")) {
            let wrong = format!(
                "{} is for a server that LINA starts, and url_file names one that runs already",
                local.name
            );
            return Err(section.error(local.line, &wrong));
        }
        Ok(Self::Server {
            url_file: section.path("url_file")?,
            password_file: section.path("password_file")?,
        })
    }
}

impl Browser {
    fn read(section: &Section) -> Result<Self, String> {
        section.expect(&["program", "arg"])?;
        let program = section.get("program");
        Ok(Self {
            program: program.map(|program| section.folder.join(program.value)),
            args: section.all("arg").map(|arg| arg.value.into()).collect(),
        })
    }
}

impl Workers {
    fn read(section: &Section) -> Result<Self, String> {
        section.expect(&["listen", "tool"])?;
        let tools: Vec<_> = section
            .all("tool")
            .map(|tool| tool.value.to_owned())
            .collect();
        if tools.is_empty() {
            return Err(section.error(section.line, "missing tool"));
        }
        // An invitation is a file with the name of its tool.
        if let Some(tool) = section.all("tool").find(|tool| tool.value.contains('/')) {
            return Err(section.error(tool.line, "a tool is a name and not a path"));
        }
        Ok(Self {
            listen: section.required("listen")?.value.to_owned(),
            tools,
        })
    }
}

impl Model {
    fn read(section: &Section) -> Result<Self, String> {
        section.expect(&[
            "url",
            "protocol",
            "name",
            "key_file",
            "key_env",
            "effort",
            "max_output",
            "context",
        ])?;
        let url = section.required("url")?;
        if !is_address(url.value, is_near) {
            let wrong = "url is an https:// address, or an http:// address on this machine or in your private network";
            return Err(section.error(url.line, wrong));
        }
        let key = match (section.get("key_file"), section.get("key_env")) {
            (Some(file), None) => Key::File(section.folder.join(file.value)),
            (None, Some(name)) if !name.value.contains('=') => Key::Env(name.value.to_owned()),
            (None, Some(name)) => {
                return Err(section.error(name.line, "key_env takes only the name of a variable"));
            }
            _ => {
                let wrong = "the model needs either key_file or key_env";
                return Err(section.error(section.line, wrong));
            }
        };
        let max_output = section.number("max_output", 1..=1_000_000)?;
        Ok(Self {
            url: url.value.to_owned(),
            protocol: section.required("protocol")?.value.to_owned(),
            name: section.required("name")?.value.to_owned(),
            key,
            effort: section.text("effort").unwrap_or_else(|| "none".into()),
            max_output: max_output.unwrap_or(MAX_OUTPUT) as u32,
            context: section.number("context", 1..=100_000_000)?,
        })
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
                None => beside_core("lina-telegram")?,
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
                is_private,
                "bot_api is an https:// address, or an http:// address on this machine",
            )?,
        })
    }
}

/// Over plain HTTP the token of the bot must not leave this machine.
fn is_private(url: &str) -> bool {
    is_address(url, |ip| ip.is_loopback())
}

/// This machine or a private network, such as the one at home. The owner names the model's server
/// in the settings, so it may be there. Pages that a worker reads on the web never may.
fn is_near(ip: IpAddr) -> bool {
    match ip.to_canonical() {
        IpAddr::V4(ip) => ip.is_loopback() || ip.is_private() || ip.is_link_local(),
        IpAddr::V6(ip) => ip.is_loopback() || ip.is_unique_local() || ip.is_unicast_link_local(),
    }
}

/// An `https://` address, or an `http://` one whose host has only addresses that `near` allows.
fn is_address(url: &str, near: fn(IpAddr) -> bool) -> bool {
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
    if !local {
        return true;
    }
    let name = target.rsplit_once(':').map_or("", |(name, _)| name);
    match target.to_socket_addrs() {
        Ok(found) => {
            let found: Vec<_> = found.collect();
            !found.is_empty() && found.iter().all(|address| near(address.ip()))
        }
        // Such a name only exists on the local link, and its machine can be off for now.
        Err(_) if name.to_ascii_lowercase().ends_with(".local") => {
            near(Ipv4Addr::new(169, 254, 0, 1).into())
        }
        Err(_) => false,
    }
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
fn mail(section: &Section, demo: bool) -> Result<PathBuf, String> {
    if !demo {
        // The core remembers what it sent, so it needs no trial.
        section.expect(&["account_file"])?;
        return section.path("account_file");
    }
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
    format!("{}:{line}: {wrong}", name(file))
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
        let seconds = self.number(name, 1..=MOST_SECONDS)?;
        Ok(Duration::from_secs(seconds.unwrap_or(default)))
    }

    fn number(&self, name: &str, right: RangeInclusive<u64>) -> Result<Option<u64>, String> {
        let Some(setting) = self.get(name) else {
            return Ok(None);
        };
        let number = setting.value.parse().ok();
        let number = number.filter(|number| right.contains(number));
        number.map(Some).ok_or_else(|| {
            let wrong = format!(
                "{name} is a number from {} to {}",
                right.start(),
                right.end()
            );
            self.error(setting.line, &wrong)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_ledger_lies_outside_of_what_a_backup_brings_back() {
        let home = std::env::temp_dir().join(format!("lina-config-{}", std::process::id()));
        let home_name = home.file_name().unwrap().to_str().unwrap().to_owned();
        fs::create_dir_all(home.join("data")).unwrap();
        for (link, to) in [
            ("link", "data"),
            // The data folder is not there before the first start.
            ("early", "new"),
            ("deep", "new/inner"),
            ("aside", "sent-2"),
            ("loop", "loop"),
        ] {
            std::os::unix::fs::symlink(to, home.join(link)).unwrap();
        }
        let read = |settings: &str| {
            let file = home.join("lina.conf");
            let model = "[model]\nurl = https://api.example\nprotocol = openai-chat\nname = m\nkey_env = K\n";
            let (settings, postgres) = settings.split_once('|').unwrap_or((settings, ""));
            fs::write(&file, format!("{settings}\n{model}{postgres}")).unwrap();
            Config::core(&file).map(|(_, core)| core.ledger)
        };
        let real = home.canonicalize().unwrap();
        for (settings, place) in [
            ("data = data", real.join("data-ledger")),
            ("data = new", real.join("new-ledger")),
            // The data folder can be the home folder.
            (
                "data = .",
                real.with_file_name(format!("{home_name}-ledger")),
            ),
            ("data = data\nledger = sent", home.join("sent")),
            ("data = data\nledger = data-2", home.join("data-2")),
            ("data = new\nledger = aside", home.join("aside")),
            ("data = new\nledger = loop", home.join("loop")),
        ] {
            assert_eq!(read(settings), Ok(place), "{settings}");
        }
        for settings in [
            "data = data\nledger = data",
            "data = data\nledger = data/ledger",
            "data = data\nledger = new/../data/ledger",
            "data = data\nledger = link/ledger",
            "data = new\nledger = early",
            "data = new\nledger = early/ledger",
            "data = new\nledger = deep/../ledger",
            "data = early\nledger = new/ledger",
            "data = .\nledger = ledger",
            "data = data\nledger = base/ledger|[postgres]\nfolder = base",
        ] {
            let wrong = read(settings).unwrap_err();
            assert!(
                wrong.starts_with("lina.conf:2: ledger lies in"),
                "{settings}: {wrong}"
            );
        }
        fs::remove_dir_all(&home).unwrap();
    }

    #[test]
    fn a_model_may_run_in_the_private_network_but_plain_http_never_goes_to_the_internet() {
        for near in [
            "http://127.0.0.1:11434/v1",
            "http://192.168.0.20:11434/v1",
            "http://10.1.2.3:8000",
            "http://172.16.0.9",
            "http://172.31.255.1:1234/v1",
            "http://[fd00::20]:11434",
            "http://no_such_model.local:11434",
            "https://api.example/v1",
        ] {
            assert!(is_address(near, is_near), "{near}");
        }
        for far in [
            "http://192.0.2.1:11434",
            "http://no-such-host.invalid",
            "http://8.8.8.8/v1",
            "http://172.32.0.1",
            "http://[2001:db8::1]:11434",
            "http://key@192.168.0.20",
            "ftp://192.168.0.20",
        ] {
            assert!(!is_address(far, is_near), "{far}");
        }
        // The bridge refuses such an address of the bot itself.
        assert!(!is_private("http://192.168.0.20:8081"));
        assert!(!is_private("http://no_such_model.local:8081"));
    }
}
