//! Work kits: the manifest every kit declares in `toolbox/kits/<kind>/manifest.yaml` (toolbox/kits/README.md), parsed
//! from the text the build holds. Nothing here reads a file, so a manifest written at runtime is never one.

pub mod evidence;
pub mod refs;

use std::collections::HashSet;
use std::fmt;
use std::sync::LazyLock;

use serde::de::{self, Visitor};
use serde::{Deserialize, Deserializer, Serialize};

use crate::goals::Needs;
use crate::permissions::policy::private_host;
use crate::permissions::spend;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Manifest {
    pub kind: Name,
    /// Why no run may use the kit yet. The core refuses its tasks and queued runs with this.
    pub unavailable: Option<Unavailable>,
    pub skills: Skills,
    pub tools: Vec<Name>,
    pub machine: Needs,
    /// Candidates for where a run may send, besides the core and the model gateway. Reading is not declared here.
    pub outbound: Vec<Host>,
    pub writes: Vec<Write>,
    pub secrets: Vec<Name>,
    pub spend_limit: SpendLimit,
    /// The paid tools in the spend gate's own form. A declared tool is only priced: whether a call runs is the gate's
    /// decision.
    pub paid_tools: spend::Manifest,
    /// Steps a run takes only when its task allows them.
    pub ask_first: Vec<Name>,
    pub checks: Checks,
    pub result: ResultShape,
    pub origin: Origin,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Unavailable {
    /// What a caller tells one cause from another by, such as `permission_unconfirmed`.
    pub code: Name,
    pub reason: String,
}

/// Operations implemented by trusted adapters. A worker cannot supply an operation label.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Write {
    GitPush,
    PullRequest,
    Merge,
    Upload,
    MailSend,
    MessageSend,
    OrderPlace,
}

pub(crate) fn code_write(operation: Write) -> bool {
    bundled()
        .iter()
        .any(|kit| kit.kind.as_str() == "code" && kit.writes.contains(&operation))
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Skills {
    /// Always on, through the worker prompt.
    pub entry: Vec<Name>,
    pub listed: Listed,
    /// Given only to a run whose task names them.
    pub on_request: Vec<Name>,
    pub never: Vec<Name>,
}

impl Skills {
    /// Whether a run whose task names the skills `requested` is given the skill `name`, where `kits` are the kits
    /// shipped beside this one. `listed: all` leaves out a skill another kit names under `entry`: it is that kit's
    /// way in, for its own kind of work.
    pub fn gives(&self, name: &str, requested: &[String], kits: &[Manifest]) -> bool {
        let among = |names: &[Name]| names.iter().any(|n| n.0 == name);
        if among(&self.never) {
            return false;
        }
        if among(&self.entry) {
            return true;
        }
        if among(&self.on_request) {
            return requested.iter().any(|r| r == name);
        }
        match &self.listed {
            Listed::All => !kits.iter().any(|kit| among(&kit.skills.entry)),
            Listed::Names(listed) => among(listed),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(try_from = "ListedText")]
pub enum Listed {
    /// Every skill the core ships.
    All,
    Names(Vec<Name>),
}

#[derive(Deserialize)]
#[serde(untagged)]
enum ListedText {
    Word(String),
    Names(Vec<Name>),
}

impl TryFrom<ListedText> for Listed {
    type Error = String;

    fn try_from(text: ListedText) -> Result<Self, String> {
        match text {
            ListedText::Names(names) => Ok(Listed::Names(names)),
            ListedText::Word(word) if word == "all" => Ok(Listed::All),
            ListedText::Word(word) => {
                Err(format!("listed is `all` or a list of names, not `{word}`"))
            }
        }
    }
}

/// A reference to where a kit's paid calls are bounded. It grants no budget and approves no call: the spend gate
/// alone reads `paid_tools` and decides what runs.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SpendLimit {
    /// The kit makes no paid call.
    None,
    /// Paid calls run only inside the budgets the person set.
    Budget,
}

/// Split by who decides, so a check a model judges cannot stand among the ones that prove a run.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Checks {
    #[serde(deserialize_with = "serde_norway::with::singleton_map_recursive::deserialize")]
    pub proof: Vec<Proof>,
    pub judged: Vec<Name>,
}

/// A deterministic check the core runs again or verifies itself.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Proof {
    /// The forge's check of the run's branch.
    Forge,
    /// The files the result names, as the core holds them.
    Artifacts,
    /// A script one of the kit's skills ships.
    Rerun(Script),
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ResultShape {
    /// What a finished run names under `artifacts` in its result.
    pub artifacts: Vec<Name>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Origin {
    /// Shipped in this repository at the core's own commit, certified by its merge, and sandboxed.
    Bundled,
    /// A kit from someone else: pinned, installed on the owner's approval, and sandboxed.
    Plugin { source: String, commit: String },
    /// A user's private work kit: versioned in user-scoped storage, approved by its owner, and sandboxed.
    Private,
}

impl Origin {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Bundled => "bundled",
            Self::Plugin { .. } => "plugin",
            Self::Private => "private",
        }
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct OriginText {
    source: String,
    commit: String,
    approval: Approval,
    sandbox: bool,
}

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum Approval {
    Merge,
    Owner,
}

impl TryFrom<OriginText> for Origin {
    type Error = Error;

    fn try_from(text: OriginText) -> Result<Self, Error> {
        let pinned = |commit: &str| {
            commit.len() == 40
                && commit
                    .bytes()
                    .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
        };
        match (text.source.as_str(), text.commit.as_str(), text.approval) {
            _ if !text.sandbox => Err(Error::Origin),
            ("lina", "lina", Approval::Merge) => Ok(Origin::Bundled),
            ("private", "private", Approval::Owner) => Ok(Origin::Private),
            (source, commit, Approval::Owner)
                if pinned(commit)
                    && url::Url::parse(source).is_ok_and(|url| url.scheme() == "https") =>
            {
                Ok(Origin::Plugin {
                    source: text.source,
                    commit: text.commit,
                })
            }
            _ => Err(Error::Origin),
        }
    }
}

/// A name of a kind, skill, tool, secret, step, check or artifact: 1 to 64 ASCII letters, digits, `.`, `_` and `-`,
/// starting with a letter or digit.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(try_from = "Text")]
pub struct Name(String);

impl Name {
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl TryFrom<Text> for Name {
    type Error = String;

    fn try_from(Text(text): Text) -> Result<Self, String> {
        if named(&text) {
            Ok(Name(text))
        } else {
            Err(format!("`{text}` is not a name"))
        }
    }
}

fn named(text: &str) -> bool {
    let rest = |b: u8| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-');
    matches!(
        text.as_bytes(),
        [first, others @ ..]
            if first.is_ascii_alphanumeric() && others.len() < 64 && others.iter().copied().all(rest)
    )
}

/// A host name a run may send to, held in lowercase: labels joined by dots as a URL can carry them, with no scheme,
/// port, path or wildcard, and neither an address nor a name of this machine or its private network. It only names a
/// candidate; the node's gate decides each send.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(try_from = "Text")]
pub struct Host(String);

impl Host {
    pub fn as_str(&self) -> &str {
        &self.0
    }

    pub fn parse(text: &str) -> Result<Self, String> {
        Self::try_from(Text(text.to_owned()))
    }
}

impl TryFrom<Text> for Host {
    type Error = String;

    fn try_from(Text(mut text): Text) -> Result<Self, String> {
        text.make_ascii_lowercase();
        let label = |label: &str| {
            (1..=63).contains(&label.len())
                && !label.starts_with('-')
                && !label.ends_with('-')
                && label
                    .bytes()
                    .all(|b| matches!(b, b'a'..=b'z' | b'0'..=b'9' | b'-'))
        };
        let public = matches!(
            url::Host::parse(&text),
            Ok(url::Host::Domain(name)) if !private_host(&url::Host::Domain(name.as_str()))
        );
        if text.len() <= 253 && text.split('.').all(label) && public {
            Ok(Host(text))
        } else {
            Err(format!("`{text}` is not a host name"))
        }
    }
}

/// A file a skill ships, as `<skill>/<path in its folder>`: the path under the skills folder, each part a name. A
/// skill's files reach the core and the run at one version, so the run can try the check the core runs again.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(try_from = "Text")]
pub struct Script(String);

impl Script {
    pub fn as_str(&self) -> &str {
        &self.0
    }

    pub fn skill(&self) -> &str {
        self.0.split('/').next().unwrap_or_default()
    }
}

impl TryFrom<Text> for Script {
    type Error = String;

    fn try_from(Text(text): Text) -> Result<Self, String> {
        if text.contains('/') && text.split('/').all(named) {
            Ok(Script(text))
        } else {
            Err(format!("`{text}` is not a file in a skill's folder"))
        }
    }
}

/// A YAML string. Asked for a string, the YAML reader hands over any plain scalar as written, so a bare `null`, `true`
/// or `123` would pass for a name; asked for any value, it types them first.
pub(crate) struct Text(pub(crate) String);

impl<'de> Deserialize<'de> for Text {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct Typed;

        impl Visitor<'_> for Typed {
            type Value = Text;

            fn expecting(&self, formatter: &mut fmt::Formatter) -> fmt::Result {
                formatter.write_str("a string")
            }

            fn visit_str<E: de::Error>(self, text: &str) -> Result<Text, E> {
                Ok(Text(text.to_owned()))
            }
        }

        deserializer.deserialize_any(Typed)
    }
}

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("the manifest is not read: {0}")]
    Unread(#[from] serde_norway::Error),
    #[error("the manifest declares the kind {declared}, and the kit is {kind}")]
    Kind { kind: String, declared: String },
    #[error("skills.entry names no skill, so a run has no way into the kit")]
    NoEntry,
    #[error("skills names {0} twice; a skill stands in one list, once")]
    Twice(String),
    #[error(
        "spend_limit and paid_tools disagree: `none` goes with no paid tool, `budget` with at least one"
    )]
    Spend,
    #[error("checks names no check, so the core has nothing to read")]
    NoCheck,
    #[error("the check {0} is not a file of a skill the kit gives a run")]
    Check(String),
    #[error(
        "origin is neither LINA's own (source `lina`, commit `lina`, approval `merge`, sandbox `true`), \
         a plugin's (an https source, a 40-character commit, approval `owner`, sandbox `true`), \
         nor a private kit's (source `private`, commit `private`, approval `owner`, sandbox `true`)"
    )]
    Origin,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Declared {
    kind: Name,
    #[serde(default)]
    unavailable: Option<Unavailable>,
    skills: Skills,
    tools: Vec<Name>,
    machine: Needs,
    outbound: Vec<Host>,
    #[serde(default)]
    writes: Vec<Write>,
    secrets: Vec<Name>,
    spend_limit: SpendLimit,
    #[serde(deserialize_with = "paid_tools")]
    paid_tools: spend::Manifest,
    ask_first: Vec<Name>,
    checks: Checks,
    result: ResultShape,
    origin: OriginText,
}

/// `paid_tools` read by the spend gate's own rules. A price is a YAML map such as `{per_call: 1}`, which the YAML
/// reader takes for a variant only when asked to.
fn paid_tools<'de, D: Deserializer<'de>>(deserializer: D) -> Result<spend::Manifest, D::Error> {
    struct List(spend::Manifest);

    impl<'de> Deserialize<'de> for List {
        fn deserialize<E: Deserializer<'de>>(deserializer: E) -> Result<Self, E::Error> {
            spend::Manifest::from_list(deserializer).map(List)
        }
    }

    serde_norway::with::singleton_map_recursive::deserialize::<List, D>(deserializer)
        .map(|list| list.0)
}

/// The manifest of the kit `kind`, from the text the build holds for it.
pub fn parse(kind: &str, manifest: &str) -> Result<Manifest, Error> {
    let declared: Declared = serde_norway::from_str(manifest)?;
    if declared.kind.0 != kind {
        return Err(Error::Kind {
            kind: kind.to_owned(),
            declared: declared.kind.0,
        });
    }
    let skills = &declared.skills;
    if skills.entry.is_empty() {
        return Err(Error::NoEntry);
    }
    let listed = match &skills.listed {
        Listed::All => &[][..],
        Listed::Names(names) => names,
    };
    let mut seen = HashSet::new();
    for name in skills
        .entry
        .iter()
        .chain(listed)
        .chain(&skills.on_request)
        .chain(&skills.never)
    {
        if !seen.insert(name.as_str()) {
            return Err(Error::Twice(name.0.clone()));
        }
    }
    if (declared.spend_limit == SpendLimit::None) != declared.paid_tools.is_empty() {
        return Err(Error::Spend);
    }
    if declared.checks.proof.is_empty() && declared.checks.judged.is_empty() {
        return Err(Error::NoCheck);
    }
    let asked: Vec<String> = skills.on_request.iter().map(|n| n.0.clone()).collect();
    for proof in &declared.checks.proof {
        // A manifest is read alone, so no other kit narrows `all` here; the kit tests check the bundled kits together.
        if let Proof::Rerun(script) = proof
            && !skills.gives(script.skill(), &asked, &[])
        {
            return Err(Error::Check(script.0.clone()));
        }
    }
    Ok(Manifest {
        kind: declared.kind,
        unavailable: declared.unavailable,
        skills: declared.skills,
        tools: declared.tools,
        machine: declared.machine,
        outbound: declared.outbound,
        writes: declared.writes,
        secrets: declared.secrets,
        spend_limit: declared.spend_limit,
        paid_tools: declared.paid_tools,
        ask_first: declared.ask_first,
        checks: declared.checks,
        result: declared.result,
        origin: declared.origin.try_into()?,
    })
}

/// The kits this build ships, one for each folder in `toolbox/kits`, in order of kind.
pub fn bundled() -> &'static [Manifest] {
    static BUNDLED: LazyLock<Vec<Manifest>> = LazyLock::new(|| {
        [
            (
                "browser",
                include_str!("../../../../toolbox/kits/browser/manifest.yaml"),
            ),
            (
                "code",
                include_str!("../../../../toolbox/kits/code/manifest.yaml"),
            ),
            (
                "image",
                include_str!("../../../../toolbox/kits/image/manifest.yaml"),
            ),
            (
                "operations",
                include_str!("../../../../toolbox/kits/operations/manifest.yaml"),
            ),
            (
                "research",
                include_str!("../../../../toolbox/kits/research/manifest.yaml"),
            ),
            (
                "timetable",
                include_str!("../../../../toolbox/kits/timetable/manifest.yaml"),
            ),
            (
                "transcribe",
                include_str!("../../../../toolbox/kits/transcribe/manifest.yaml"),
            ),
        ]
        .into_iter()
        .map(|(kind, manifest)| {
            parse(kind, manifest)
                .unwrap_or_else(|error| panic!("toolbox/kits/{kind}/manifest.yaml: {error}"))
        })
        .collect()
    });
    &BUNDLED
}
