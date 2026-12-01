//! The selector keys `cli.impl` and `cli.rust_families`, read without Python.
//!
//! Python never reads these keys. The entry reads them from the config Python would load:
//! `<home>/config.yaml` under the managed overlay, parsed by ruamel as YAML 1.1. Any input that
//! this module cannot read exactly as that loader does is `Unreadable`, and the command is
//! handed off.

use std::collections::BTreeMap;
use std::io::ErrorKind;
use std::path::Path;

use saphyr_parser::{Event, Parser, ScalarStyle};

use crate::dotenv::{self, Sources};
use crate::env::Env;
use crate::{Impl, read_regular};

/// The selector keys of one home, with the managed overlay applied.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Selector {
    /// `cli.impl`, when its value is exactly `python` or `rust`.
    pub cli_impl: Option<Impl>,
    /// The entries of `cli.rust_families` whose value is exactly `python` or `rust`.
    pub families: BTreeMap<String, Impl>,
}

/// The entry cannot read the selector the way Python reads its config.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Unreadable;

/// Names the backend Python reads config from (`hermes_cli/config_backend.py`). Any value hands
/// off: only the file backend reads `config.yaml`.
const BACKEND_ENV: &str = "HERMES_CONFIG_BACKEND";

/// Names that change which config Python reads, or its managed overlay, once a `.env` layer sets
/// them: the backend, the managed directory and its test switch.
const CHANGES_CONFIG: &[&str] = &[BACKEND_ENV, "HERMES_MANAGED_DIR", "PYTEST_CURRENT_TEST"];

const NULL_WORDS: &[&str] = &["", "~", "null", "Null", "NULL"];
const TRUE_WORDS: &[&str] = &[
    "y", "Y", "yes", "Yes", "YES", "true", "True", "TRUE", "on", "On", "ON",
];
const FALSE_WORDS: &[&str] = &[
    "n", "N", "no", "No", "NO", "false", "False", "FALSE", "off", "Off", "OFF",
];

pub fn read(home: &Path, env: &Env, sources: &Sources) -> Result<Selector, Unreadable> {
    if env.get(BACKEND_ENV).is_some() || dotenv::may_set(home, env, sources, CHANGES_CONFIG) {
        return Err(Unreadable);
    }
    let user = read_config(&home.join("config.yaml"))?;
    if enables_secret_source(&user) || !mappings(&user, &["agent", "security"]) {
        return Err(Unreadable);
    }
    let overlay = match &sources.managed {
        Some(dir) => read_config(&dir.join("config.yaml"))?,
        None => Vec::new(),
    };
    if !mappings(&overlay, &["security"]) {
        return Err(Unreadable);
    }
    let cli = match (cli_of(user)?, cli_of(overlay)?) {
        (base, None) => base,
        (None, over) => over,
        (Some(base), Some(over)) => Some(merge(base, over)),
    };
    Ok(selector_of(cli))
}

/// The root mapping of a config file, empty when the file is missing or holds no document.
fn read_config(path: &Path) -> Result<Vec<(Key, Node)>, Unreadable> {
    let bytes = match read_regular(path) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(Vec::new()),
        Err(_) => return Err(Unreadable),
    };
    let bytes = bytes.strip_prefix(b"\xef\xbb\xbf").unwrap_or(&bytes);
    let text = std::str::from_utf8(bytes).map_err(|_| Unreadable)?;
    // Python reads the file in text mode, where every line end is `\n`.
    let text = text.replace("\r\n", "\n").replace('\r', "\n");
    match parse(&text)? {
        None => Ok(Vec::new()),
        Some(Node::Map(entries)) => Ok(entries),
        Some(_) => Err(Unreadable),
    }
}

/// Python serves the `secrets:` sources of the user config into its environment before it reads
/// config, and a source may set any name, the home among them.
fn enables_secret_source(user: &[(Key, Node)]) -> bool {
    match lookup(user, "secrets") {
        None => false,
        Some(Node::Map(sources)) => sources.iter().any(|(_, source)| match source {
            Node::Map(fields) => {
                lookup(fields, "enabled").is_some_and(|enabled| !enabled.is_word(FALSE_WORDS))
            }
            _ => false,
        }),
        Some(secrets) => !secrets.is_word(NULL_WORDS),
    }
}

/// Whether each of `names` is absent, null or a mapping. `load_config` takes the user's `agent`
/// as `dict(agent or {})` and the merged `security` as `(security or {}).get(...)`, which fail on
/// other values: Python then serves the defaults or stops.
fn mappings(root: &[(Key, Node)], names: &[&str]) -> bool {
    names.iter().all(|name| match lookup(root, name) {
        None | Some(Node::Map(_)) => true,
        Some(node) => node.is_word(NULL_WORDS),
    })
}

/// The `cli` entry, read only where YAML 1.1 and this reader agree on every value: one-line
/// flow scalars without a `${VAR}` reference, which Python would expand from the environment.
fn cli_of(root: Vec<(Key, Node)>) -> Result<Option<Node>, Unreadable> {
    let Some((_, cli)) = root
        .into_iter()
        .find(|(key, _)| *key == Key::Str("cli".into()))
    else {
        return Ok(None);
    };
    check_cli(&cli)?;
    Ok(Some(cli))
}

fn check_cli(node: &Node) -> Result<(), Unreadable> {
    match node {
        Node::Scalar(scalar) => {
            let flow = matches!(
                scalar.style,
                ScalarStyle::Plain | ScalarStyle::SingleQuoted | ScalarStyle::DoubleQuoted
            );
            (flow && scalar.one_line && !has_env_ref(&scalar.text))
                .then_some(())
                .ok_or(Unreadable)
        }
        Node::Seq(items) => items.iter().try_for_each(check_cli),
        Node::Map(entries) => entries.iter().try_for_each(|(_, value)| check_cli(value)),
    }
}

/// A match of `_ENV_REF_RE` (`\$\{([^}]+)\}`) in `hermes_cli/config.py`.
fn has_env_ref(text: &str) -> bool {
    text.match_indices("${")
        .any(|(at, _)| text[at + 2..].find('}').is_some_and(|end| end > 0))
}

/// `_deep_merge`: a mapping over a mapping merges per key, a null over a mapping keeps the
/// mapping, and anything else replaces.
fn merge(base: Node, over: Node) -> Node {
    match (base, over) {
        (Node::Map(mut entries), Node::Map(over)) => {
            for (key, value) in over {
                match entries.iter_mut().find(|(existing, _)| *existing == key) {
                    Some((_, slot)) => {
                        let old = std::mem::replace(slot, Node::Seq(Vec::new()));
                        *slot = merge(old, value);
                    }
                    None => entries.push((key, value)),
                }
            }
            Node::Map(entries)
        }
        (base @ Node::Map(_), over) if over.is_word(NULL_WORDS) => base,
        (_, over) => over,
    }
}

fn selector_of(cli: Option<Node>) -> Selector {
    let Some(Node::Map(cli)) = cli else {
        return Selector::default();
    };
    let families = match lookup(&cli, "rust_families") {
        Some(Node::Map(families)) => families
            .iter()
            .filter_map(|(key, value)| match key {
                Key::Str(name) => impl_of(value).map(|choice| (name.clone(), choice)),
                _ => None,
            })
            .collect(),
        _ => BTreeMap::new(),
    };
    Selector {
        cli_impl: lookup(&cli, "impl").and_then(impl_of),
        families,
    }
}

fn impl_of(node: &Node) -> Option<Impl> {
    match node {
        Node::Scalar(scalar) if scalar.text == "rust" => Some(Impl::Rust),
        Node::Scalar(scalar) if scalar.text == "python" => Some(Impl::Python),
        _ => None,
    }
}

fn lookup<'n>(entries: &'n [(Key, Node)], name: &str) -> Option<&'n Node> {
    entries.iter().find_map(|(key, value)| match key {
        Key::Str(key) if key == name => Some(value),
        _ => None,
    })
}

/// A YAML node as far as the selector needs it.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Node {
    Map(Vec<(Key, Node)>),
    Seq(Vec<Node>),
    Scalar(Scalar),
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Scalar {
    text: String,
    style: ScalarStyle,
    one_line: bool,
}

impl Node {
    /// A plain scalar whose text is one of `words`.
    fn is_word(&self, words: &[&str]) -> bool {
        matches!(self, Node::Scalar(scalar)
            if scalar.style == ScalarStyle::Plain && words.contains(&scalar.text.as_str()))
    }
}

/// A mapping key as a Python dict compares it after ruamel's YAML 1.1 resolution.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Key {
    Str(String),
    /// A decimal integer in canonical form. `true` is 1 and `false` is 0, as in Python.
    Int(String),
    Null,
}

impl Key {
    fn of(node: &Node) -> Result<Key, Unreadable> {
        let Node::Scalar(scalar) = node else {
            return Err(Unreadable);
        };
        match scalar.style {
            _ if !scalar.one_line => Err(Unreadable),
            ScalarStyle::SingleQuoted | ScalarStyle::DoubleQuoted => {
                Ok(Key::Str(scalar.text.clone()))
            }
            ScalarStyle::Plain => Key::plain(&scalar.text),
            ScalarStyle::Literal | ScalarStyle::Folded => Err(Unreadable),
        }
    }

    /// YAML 1.1 resolves a plain scalar by its first character (ruamel's `implicit_resolvers`).
    /// Nulls, booleans, plain decimals and strings are certain. Other numbers and timestamps
    /// are not. An empty key is where saphyr reads a line that ruamel fails on, such as a second
    /// `: value` after an explicit key.
    fn plain(text: &str) -> Result<Key, Unreadable> {
        if text.is_empty() {
            return Err(Unreadable);
        }
        if NULL_WORDS.contains(&text) {
            return Ok(Key::Null);
        }
        if TRUE_WORDS.contains(&text) {
            return Ok(Key::Int("1".into()));
        }
        if FALSE_WORDS.contains(&text) {
            return Ok(Key::Int("0".into()));
        }
        if !text.starts_with(|c: char| c.is_ascii_digit() || matches!(c, '-' | '+' | '.')) {
            return Ok(Key::Str(text.to_owned()));
        }
        let (negative, digits) = match text.split_at(1) {
            ("-", rest) => (true, rest),
            ("+", rest) => (false, rest),
            _ => (false, text),
        };
        let decimal = digits == "0"
            || (digits.starts_with(|c: char| ('1'..='9').contains(&c))
                && digits.bytes().all(|byte| byte.is_ascii_digit()));
        match (decimal, negative && digits != "0") {
            (false, _) => Err(Unreadable),
            (true, true) => Ok(Key::Int(format!("-{digits}"))),
            (true, false) => Ok(Key::Int(digits.to_owned())),
        }
    }
}

/// The characters ruamel accepts, less those that YAML 1.1 and saphyr's YAML 1.2 read apart:
/// NEL, LS and PS break lines in 1.1, and tabs and an inner BOM are where the two disagree.
fn readable_char(c: char) -> bool {
    matches!(c, '\n' | ' '..='~' | '\u{a0}'..='\u{d7ff}' | '\u{e000}'..='\u{fffd}' | '\u{10000}'..)
        && !matches!(c, '\u{2028}' | '\u{2029}' | '\u{feff}')
}

/// Plain scalars that saphyr's YAML 1.2 reads and ruamel's YAML 1.1 does not: one that starts
/// with an indicator; the merge key `<<` and the value key `=`, which ruamel cannot build; and,
/// inside a flow collection, one that holds `?` or `:`, where 1.1 can read an indicator.
fn plain_agrees(text: &str, in_flow: bool) -> bool {
    let mut chars = text.chars();
    let first = chars.next();
    let indicator = matches!(
        first,
        Some('[' | ']' | '{' | '}' | ',' | '#' | '&' | '*' | '!' | '|' | '>' | '\'' | '"')
            | Some('%' | '@' | '`')
    ) || (matches!(first, Some('-' | '?' | ':'))
        && matches!(chars.next(), None | Some(' ')));
    !indicator && text != "<<" && text != "=" && !(in_flow && text.contains(['?', ':']))
}

/// Whether ruamel can build the value YAML 1.1 resolves `text` to. A timestamp out of range, an
/// integer with no digit once `_` is dropped (`0x_`), a float with no digit (`._`) and a decimal
/// longer than Python converts fail the whole file. Checking a date's range is not worth its
/// cost, so anything shaped like a timestamp counts as failing, and so does a number of more than
/// 640 digits, the lowest limit Python's conversion can be set to.
fn builds(text: &str) -> bool {
    if !text.starts_with(|c: char| c.is_ascii_digit() || matches!(c, '-' | '+' | '.')) {
        return true;
    }
    let bytes = text.as_bytes();
    let timestamp =
        bytes.len() > 4 && bytes[..4].iter().all(u8::is_ascii_digit) && bytes[4] == b'-';
    let int: String = text
        .strip_prefix(['-', '+'])
        .unwrap_or(text)
        .chars()
        .filter(|&c| c != '_')
        .collect();
    let int_no_digit = matches!(int.as_str(), "" | "0b" | "0x");
    let float_no_digit = text.strip_prefix('.').is_some_and(|rest| {
        rest.split(['e', 'E'])
            .next()
            .is_some_and(|mantissa| !mantissa.is_empty() && mantissa.bytes().all(|b| b == b'_'))
    });
    let long = bytes.iter().filter(|byte| byte.is_ascii_digit()).count() > 640;
    !(timestamp || int_no_digit || float_no_digit || long)
}

/// ruamel fails on a key that runs more than 1024 characters from its start to its `:`.
fn key_too_long(chars: &[char], start: usize, end: usize) -> bool {
    let colon = end + chars[end..].iter().take_while(|&&c| c == ' ').count();
    colon - start > 1024
}

struct Frame {
    /// The line a flow collection opens on, `None` for a block collection.
    flow_line: Option<usize>,
    body: Body,
}

enum Body {
    Seq(Vec<Node>),
    Map {
        entries: Vec<(Key, Node)>,
        key: Option<Key>,
    },
}

impl Frame {
    fn add(&mut self, node: Node) -> Result<(), Unreadable> {
        match &mut self.body {
            Body::Seq(items) => items.push(node),
            Body::Map {
                key: key @ None, ..
            } => *key = Some(Key::of(&node)?),
            Body::Map { entries, key } => {
                let key = key.take().ok_or(Unreadable)?;
                // ruamel fails the whole file on a duplicate key.
                if entries.iter().any(|(existing, _)| *existing == key) {
                    return Err(Unreadable);
                }
                entries.push((key, node));
            }
        }
        Ok(())
    }

    /// YAML 1.1 and 1.2 break lines inside a flow collection apart, so one must close on the
    /// line it opens on.
    fn close(self, line: usize) -> Result<Node, Unreadable> {
        if self.flow_line.is_some_and(|open| open != line) {
            return Err(Unreadable);
        }
        Ok(match self.body {
            Body::Seq(items) => Node::Seq(items),
            Body::Map { entries, .. } => Node::Map(entries),
        })
    }
}

/// `load_config` copies the config recursively, and Python's recursion limit fails it at some 500
/// levels of nesting, fewer when the call itself runs deeper. No config comes near this.
const MAX_DEPTH: usize = 64;

/// The one document of `text`, or `None` for an empty stream or a null document. Directives,
/// document end markers, a second document, anchors, aliases and tags are `Unreadable`: ruamel
/// fails on an end marker that ends no document, where saphyr reads an empty stream.
fn parse(text: &str) -> Result<Option<Node>, Unreadable> {
    if !text.chars().all(readable_char)
        || text
            .lines()
            .any(|line| line.starts_with('%') || line.starts_with("..."))
    {
        return Err(Unreadable);
    }
    let chars: Vec<char> = text.chars().collect();
    let mut stack: Vec<Frame> = Vec::new();
    let mut root = None;
    let mut documents = 0;
    for event in Parser::new_from_str(text) {
        let (event, span) = event.map_err(|_| Unreadable)?;
        let start = |anchor: usize, tagged: bool| {
            untagged(anchor, tagged)?;
            if stack.len() >= MAX_DEPTH {
                return Err(Unreadable);
            }
            let flow = matches!(chars.get(span.start.index()), Some('{' | '['));
            Ok::<_, Unreadable>(flow.then_some(span.start.line()))
        };
        let node = match event {
            Event::StreamStart | Event::StreamEnd | Event::DocumentEnd | Event::Nothing => {
                continue;
            }
            Event::DocumentStart(_) => {
                documents += 1;
                if documents > 1 {
                    return Err(Unreadable);
                }
                continue;
            }
            Event::Alias(_) => return Err(Unreadable),
            Event::Scalar(text, style, anchor, tag) => {
                untagged(anchor, tag.is_some())?;
                let in_flow = stack.iter().any(|frame| frame.flow_line.is_some());
                // In a flow collection, YAML 1.2 reads `x:` before `,`, `]` or `}` as a key
                // with an empty value, where YAML 1.1 reads it as the scalar `x:`.
                let glued_colon = chars.get(span.end.index()) == Some(&':')
                    && chars.get(span.end.index() + 1) != Some(&' ');
                if style == ScalarStyle::Plain
                    && (!plain_agrees(&text, in_flow) || (in_flow && glued_colon) || !builds(&text))
                {
                    return Err(Unreadable);
                }
                let is_key = matches!(
                    stack.last(),
                    Some(Frame {
                        body: Body::Map { key: None, .. },
                        ..
                    })
                );
                if is_key && key_too_long(&chars, span.start.index(), span.end.index()) {
                    return Err(Unreadable);
                }
                Node::Scalar(Scalar {
                    text: text.into_owned(),
                    style,
                    one_line: span.start.line() == span.end.line(),
                })
            }
            Event::SequenceStart(anchor, tag) => {
                let flow_line = start(anchor, tag.is_some())?;
                stack.push(Frame {
                    flow_line,
                    body: Body::Seq(Vec::new()),
                });
                continue;
            }
            Event::MappingStart(anchor, tag) => {
                let flow_line = start(anchor, tag.is_some())?;
                stack.push(Frame {
                    flow_line,
                    body: Body::Map {
                        entries: Vec::new(),
                        key: None,
                    },
                });
                continue;
            }
            Event::SequenceEnd | Event::MappingEnd => {
                stack.pop().ok_or(Unreadable)?.close(span.start.line())?
            }
        };
        match stack.last_mut() {
            Some(frame) => frame.add(node)?,
            None => root = Some(node),
        }
    }
    Ok(root.filter(|node| !node.is_word(NULL_WORDS)))
}

fn untagged(anchor: usize, tagged: bool) -> Result<(), Unreadable> {
    if anchor != 0 || tagged {
        return Err(Unreadable);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::ffi::OsString;
    use std::fs;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use super::*;

    /// One temp layout: a `home`, a `checkout` and a `managed` directory under a fresh root.
    struct Layout {
        root: PathBuf,
    }

    impl Layout {
        fn new() -> Self {
            static NEXT: AtomicUsize = AtomicUsize::new(0);
            let root = std::env::temp_dir().join(format!(
                "lina-selector-{}-{}",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            ));
            for dir in ["home", "checkout", "managed"] {
                fs::create_dir_all(root.join(dir)).unwrap();
            }
            Self { root }
        }

        fn path(&self, relative: &str) -> PathBuf {
            self.root.join(relative)
        }

        fn write(&self, relative: &str, contents: impl AsRef<[u8]>) -> &Self {
            let path = self.path(relative);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, contents).unwrap();
            self
        }

        /// Reads `home` under the managed scope in `managed`, with `extra` in the environment.
        fn read_with(
            &self,
            home: &str,
            extra: &[(&str, OsString)],
        ) -> Result<Selector, Unreadable> {
            let managed = ("HERMES_MANAGED_DIR", self.path("managed").into_os_string());
            let env: Env = std::iter::once(managed)
                .chain(extra.iter().cloned())
                .collect();
            let sources = Sources::of(Some(&self.path("checkout")), &env).ok_or(Unreadable)?;
            read(&self.path(home), &env, &sources)
        }

        fn read(&self) -> Result<Selector, Unreadable> {
            self.read_with("home", &[])
        }
    }

    impl Drop for Layout {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.root);
        }
    }

    fn selector(cli_impl: Option<Impl>, families: &[(&str, Impl)]) -> Selector {
        Selector {
            cli_impl,
            families: families
                .iter()
                .map(|&(name, choice)| (name.to_owned(), choice))
                .collect(),
        }
    }

    fn config(text: &str) -> Result<Selector, Unreadable> {
        Layout::new().write("home/config.yaml", text).read()
    }

    fn with_overlay(user: Option<&str>, managed: &str) -> Result<Selector, Unreadable> {
        let layout = Layout::new();
        if let Some(user) = user {
            layout.write("home/config.yaml", user);
        }
        layout.write("managed/config.yaml", managed).read()
    }

    const RUST: Option<Impl> = Some(Impl::Rust);

    #[test]
    fn a_home_without_config_reads_as_the_default() {
        assert_eq!(Layout::new().read(), Ok(Selector::default()));
    }

    #[test]
    fn an_empty_or_null_config_reads_as_the_default() {
        for text in [
            "",
            "\u{feff}",
            "# a comment\n",
            "---\n",
            "~\n",
            "null\n",
            "{}\n",
        ] {
            assert_eq!(config(text), Ok(Selector::default()), "{text:?}");
        }
    }

    #[test]
    fn exact_values_select() {
        let cases = [
            ("cli:\n  impl: rust\n", selector(RUST, &[])),
            ("cli:\n  impl: python\n", selector(Some(Impl::Python), &[])),
            ("cli: {impl: 'rust'}\n", selector(RUST, &[])),
            (
                "\"cli\":\n  impl: \"python\" # back\n",
                selector(Some(Impl::Python), &[]),
            ),
            (
                "cli:\n  expose_on_path: true\n  impl: rust\n",
                selector(RUST, &[]),
            ),
            (
                "cli:\n  impl: rust\n  rust_families:\n    logs: python\n    cron: rust\n",
                selector(RUST, &[("cron", Impl::Rust), ("logs", Impl::Python)]),
            ),
            (
                "cli:\n  rust_families: {logs: rust}\n",
                selector(None, &[("logs", Impl::Rust)]),
            ),
        ];
        for (text, expected) in cases {
            assert_eq!(config(text), Ok(expected), "{text:?}");
        }
    }

    #[test]
    fn any_other_value_is_the_default() {
        for text in [
            "cli:\n  impl: Rust\n",
            "cli:\n  impl: \"rust \"\n",
            "cli:\n  impl: yes\n",
            "cli:\n  impl: 1\n",
            "cli:\n  impl:\n",
            "cli:\n  impl: [rust]\n",
            "cli:\n  impl: \"${}\"\n",
            "cli:\n  impl: $rust\n",
            "cli:\n  rust_families:\n    logs: Rust\n    cron: 1\n",
            "cli:\n  rust_families:\n    on: rust\n",
            "cli:\n  rust_families: rust\n",
            "cli: rust\n",
            "cli:\n",
            "cli: [impl]\n",
            "impl: rust\n",
        ] {
            assert_eq!(config(text), Ok(Selector::default()), "{text:?}");
        }
    }

    #[test]
    fn a_config_python_cannot_load_as_written_hands_off() {
        let cases: [(&str, &[u8]); 6] = [
            ("not UTF-8", b"cli:\n  impl: rust\nx: \xff\n"),
            ("UTF-16", b"\xff\xfec\x00l\x00i\x00:\x00"),
            ("a parse error", b"cli: {impl: rust\n"),
            ("a list root", b"- cli\n"),
            ("a scalar root", b"rust\n"),
            (
                "a duplicate key",
                b"cli:\n  impl: rust\ncli:\n  impl: python\n",
            ),
        ];
        for (case, bytes) in cases {
            let layout = Layout::new();
            layout.write("home/config.yaml", bytes);
            assert_eq!(layout.read(), Err(Unreadable), "{case}");
        }
        let layout = Layout::new();
        fs::create_dir(layout.path("home/config.yaml")).unwrap();
        assert_eq!(layout.read(), Err(Unreadable), "a directory");
    }

    #[test]
    fn an_env_reference_in_the_cli_section_hands_off() {
        for text in [
            "cli:\n  impl: ${LINA_IMPL}\n",
            "cli:\n  impl: \"${env:LINA_IMPL}\"\n",
            "cli:\n  rust_families:\n    logs: ${LINA_LOGS}\n",
            "cli: ${LINA_CLI}\n",
            "cli:\n  impl: rust\n  expose_on_path: x${A}y\n",
        ] {
            assert_eq!(config(text), Err(Unreadable), "{text:?}");
        }
        let elsewhere = "model:\n  api_key: ${OPENAI_API_KEY}\ncli:\n  impl: rust\n";
        assert_eq!(config(elsewhere), Ok(selector(RUST, &[])));
    }

    #[test]
    fn the_cli_section_reads_only_one_line_flow_scalars() {
        for text in [
            "cli:\n  impl: >-\n    rust\n",
            "cli:\n  impl: |-\n    rust\n",
            "cli:\n  impl: ru\n    st\n",
            "cli:\n  impl: \"ru\n    st\"\n",
        ] {
            assert_eq!(config(text), Err(Unreadable), "{text:?}");
        }
        assert_eq!(
            config("cli:\n  impl: \"\\x72ust\"\n"),
            Ok(selector(RUST, &[]))
        );
        let block_elsewhere = "prompt: |\n  one\n  two\ncli:\n  impl: rust\n";
        assert_eq!(config(block_elsewhere), Ok(selector(RUST, &[])));
    }

    /// Each row gives the same `cli` as Python's `load_config()` on the same layout.
    #[test]
    fn the_managed_overlay_wins_per_key() {
        let user = "cli:\n  impl: python\n  rust_families:\n    logs: rust\n    cron: rust\n";
        let managed = "cli:\n  impl: rust\n  rust_families:\n    logs: python\n";
        assert_eq!(
            with_overlay(Some(user), managed),
            Ok(selector(
                RUST,
                &[("cron", Impl::Rust), ("logs", Impl::Python)]
            ))
        );
        let cases = [
            (Some("cli:\n  impl: rust\n"), "cli:\n", selector(RUST, &[])),
            (
                Some("cli:\n  rust_families:\n    logs: rust\n"),
                "cli:\n  rust_families: ~\n",
                selector(None, &[("logs", Impl::Rust)]),
            ),
            (
                Some("cli:\n  impl: rust\n"),
                "cli: off\n",
                Selector::default(),
            ),
            (
                Some("cli:\n  impl: rust\n"),
                "cli:\n  impl: ~\n",
                Selector::default(),
            ),
            (
                Some("cli: x\n"),
                "cli:\n  impl: rust\n",
                selector(RUST, &[]),
            ),
            (None, "cli:\n  impl: rust\n", selector(RUST, &[])),
            (Some("cli:\n  impl: rust\n"), "", selector(RUST, &[])),
        ];
        for (user, managed, expected) in cases {
            assert_eq!(
                with_overlay(user, managed),
                Ok(expected),
                "{user:?} {managed:?}"
            );
        }
    }

    #[test]
    fn a_managed_config_python_would_skip_hands_off() {
        for managed in [
            "cli:\n  impl: rust\n  impl: rust\n",
            "- a\n",
            "cli: {impl: rust\n",
            "cli:\n  impl: ${LINA_IMPL}\n",
        ] {
            let user = Some("cli:\n  impl: python\n");
            assert_eq!(with_overlay(user, managed), Err(Unreadable), "{managed:?}");
        }
    }

    #[test]
    fn the_managed_directory_follows_python() {
        let layout = Layout::new();
        layout.write("managed/config.yaml", "cli:\n  impl: rust\n");
        let managed = |value: OsString| layout.read_with("home", &[("HERMES_MANAGED_DIR", value)]);
        assert_eq!(
            managed(layout.path("missing").into()),
            Ok(Selector::default())
        );
        let file = layout.path("managed/config.yaml");
        assert_eq!(managed(file.into()), Ok(Selector::default()));
        // `str.strip` also drops the separators U+001C to U+001F.
        let padded = format!("\u{1f} {} \n", layout.path("managed").display());
        assert_eq!(managed(padded.into()), Ok(selector(RUST, &[])));
    }

    #[test]
    fn a_config_backend_in_the_environment_hands_off() {
        for value in ["remote", "file", ""] {
            let backend = [("HERMES_CONFIG_BACKEND", OsString::from(value))];
            assert_eq!(
                Layout::new().read_with("home", &backend),
                Err(Unreadable),
                "{value:?}"
            );
        }
    }

    #[test]
    fn a_dotenv_layer_that_sets_a_watched_name_hands_off() {
        let names = [
            "HERMES_CONFIG_BACKEND",
            "HERMES_MANAGED_DIR",
            "PYTEST_CURRENT_TEST",
        ];
        // The profile's files, its root's, the launch home's, the checkout's and the managed one.
        let layers = [
            "root/profiles/work/.env",
            "root/profiles/work/.op.env",
            "root/.env",
            "launch/.env",
            "checkout/.env",
            "managed/.env",
        ];
        for layer in layers {
            for name in names {
                for line in [
                    format!("{name}=x\n"),
                    format!("export {name}=x\n"),
                    format!("A=1\n  '{name}' = x\n"),
                ] {
                    let layout = Layout::new();
                    layout.write(layer, &line);
                    let launch = [("HERMES_HOME", layout.path("launch").into_os_string())];
                    let read = layout.read_with("root/profiles/work", &launch);
                    assert_eq!(read, Err(Unreadable), "{layer}: {line:?}");
                }
            }
        }
    }

    #[test]
    fn a_dotenv_line_that_sets_none_of_them_is_read() {
        for line in [
            "X=${HERMES_MANAGED_DIR}/x:$PYTEST_CURRENT_TEST\n",
            "MY_HERMES_CONFIG_BACKEND=remote\n",
            "HERMES_CONFIG_BACKENDS=remote\n",
            "OPENAI_API_KEY=sk-x\n",
            // The home step hands these off before the selector runs.
            "HERMES_HOME=/elsewhere\n",
        ] {
            let layout = Layout::new();
            layout.write("home/.env", line);
            layout.write("home/config.yaml", "cli:\n  impl: rust\n");
            assert_eq!(layout.read(), Ok(selector(RUST, &[])), "{line:?}");
        }
    }

    #[test]
    fn a_dotenv_layer_that_cannot_be_scanned_hands_off() {
        // Python rewrites a UTF-16 file and drops NUL bytes before it parses.
        for bytes in [
            &b"\xff\xfeH\x00O\x00M\x00E\x00=\x00x\x00"[..],
            b"A=1\nHO\x00ME=x\n",
        ] {
            let layout = Layout::new();
            layout.write("home/.env", bytes);
            assert_eq!(layout.read(), Err(Unreadable), "{bytes:?}");
        }
        let layout = Layout::new();
        fs::create_dir(layout.path("home/.env")).unwrap();
        assert_eq!(layout.read(), Err(Unreadable), "a directory");
    }

    #[test]
    fn a_launch_home_python_would_expand_hands_off() {
        for launch in ["~/lina", "$HOME/lina", "${HOME}/lina"] {
            let launch_home = [("HERMES_HOME", OsString::from(launch))];
            assert_eq!(
                Layout::new().read_with("home", &launch_home),
                Err(Unreadable),
                "{launch}"
            );
        }
    }

    #[test]
    fn an_enabled_secret_source_hands_off() {
        for secrets in [
            "secrets:\n  command:\n    enabled: true\n",
            "secrets:\n  bitwarden:\n    enabled: yes\n  command:\n    enabled: false\n",
            "secrets:\n  command:\n    enabled: \"false\"\n",
            "secrets: [command]\n",
        ] {
            assert_eq!(config(secrets), Err(Unreadable), "{secrets:?}");
        }
        for secrets in [
            "secrets:\n  command:\n    enabled: false\n",
            "secrets:\n  command:\n    command: helper\n",
            "secrets:\n  note: text\n",
            "secrets: {}\n",
            "secrets:\n",
        ] {
            let text = format!("{secrets}cli:\n  impl: rust\n");
            assert_eq!(config(&text), Ok(selector(RUST, &[])), "{secrets:?}");
        }
    }

    /// Python reads each of these files, then fails in `load_config`: it serves the defaults for
    /// the first, and stops with a traceback for the others.
    #[test]
    fn a_config_load_config_cannot_take_hands_off() {
        let rust = "cli:\n  impl: rust\n";
        for user in [
            "max_turns: 10\nagent: x\n",
            "agent: x\n",
            "agent: [x]\n",
            "agent: 5\n",
            "security: x\n",
        ] {
            assert_eq!(
                config(&format!("{user}{rust}")),
                Err(Unreadable),
                "{user:?}"
            );
        }
        assert_eq!(with_overlay(Some(rust), "security: x\n"), Err(Unreadable));
        for user in ["agent:\n", "agent: {max_turns: 5}\n", "security: ~\n"] {
            let text = format!("{user}{rust}");
            assert_eq!(config(&text), Ok(selector(RUST, &[])), "{user:?}");
        }
        // Python merges the managed `agent` after the step that fails on it.
        assert_eq!(
            with_overlay(Some(rust), "agent: x\n"),
            Ok(selector(RUST, &[]))
        );
        let nested = |depth: usize| -> String {
            let keys = (0..depth).map(|level| format!("{}k{level}:\n", "  ".repeat(level)));
            keys.collect::<String>() + rust
        };
        assert_eq!(config(&nested(500)), Err(Unreadable), "500 levels");
        assert_eq!(config(&nested(64)), Ok(selector(RUST, &[])), "64 levels");
    }

    #[test]
    fn the_reader_is_never_more_lenient_than_ruamel() {
        let long = |key: usize| format!("{}: 1\n", "k".repeat(key));
        let flow = |key: String| format!("a: {{{key}: 1}}\n");
        let k = |len: usize| "k".repeat(len);
        let built = [
            ("key_1024", long(1024), true, true),
            ("key_1025", long(1025), false, false),
            (
                "nested_key_1024",
                format!("a:\n  {}", long(1024)),
                true,
                true,
            ),
            (
                "nested_key_1025",
                format!("a:\n  {}", long(1025)),
                false,
                false,
            ),
            (
                "long_value",
                format!("a: {}\n", "x".repeat(5000)),
                true,
                true,
            ),
            (
                "int_4301",
                format!("a: {}\n", "1".repeat(4301)),
                false,
                false,
            ),
            ("int_641", format!("a: {}\n", "1".repeat(641)), true, false),
            (
                "sexagesimal_4301",
                format!("a: {}:30\n", "1".repeat(4301)),
                false,
                false,
            ),
            ("flow_key_1024", flow(k(1024)), true, true),
            ("flow_key_1025", flow(k(1025)), false, false),
            (
                "flow_key_1024_space_before_colon",
                flow(format!("{} ", k(1024))),
                false,
                false,
            ),
            (
                "flow_quoted_key_1022",
                flow(format!("'{}'", k(1022))),
                true,
                true,
            ),
            (
                "flow_quoted_key_1023",
                flow(format!("'{}'", k(1023))),
                false,
                false,
            ),
            (
                "flow_pair_key_1025",
                format!("a: [{}: 1]\n", k(1025)),
                false,
                false,
            ),
            (
                "flow_key_multibyte_1024",
                flow("\u{e9}".repeat(1024)),
                true,
                true,
            ),
            (
                "flow_key_multibyte_1025",
                flow("\u{e9}".repeat(1025)),
                false,
                false,
            ),
            (
                "cli_flow_long_key",
                format!("cli: {{impl: rust, '{}': 1}}\n", k(1100)),
                false,
                false,
            ),
            (
                "explicit_flow_key_1100",
                format!("a: {{? {} : 1}}\n", k(1100)),
                true,
                false,
            ),
            (
                "block_key_1024_space_before_colon",
                long(1024).replacen(':', " :", 1),
                false,
                false,
            ),
        ];
        let rows = AGAINST_RUAMEL
            .iter()
            .map(|&(name, text, ruamel, entry)| (name, text.to_owned(), ruamel, entry))
            .chain(built);
        for (name, text, ruamel, entry) in rows {
            assert!(
                ruamel || !entry,
                "{name}: the entry may not read what ruamel rejects"
            );
            assert_eq!(config(&text).is_ok(), entry, "{name}: {text:?}");
        }
    }

    /// Inputs checked against ruamel's YAML 1.1 loader (`hermes_yaml.safe_load`) in the Python
    /// entry: name, text, whether ruamel loads it, and whether the entry reads a selector from it
    /// as the whole `config.yaml`. Where the two differ, the entry is the stricter one.
    const AGAINST_RUAMEL: &[(&str, &str, bool, bool)] = &[
        ("empty", "", true, true),
        ("comment_only", "# x\n", true, true),
        ("doc_start_only", "---\n", true, true),
        ("doc_start_end", "---\n...\n", true, false),
        ("root_tilde", "~\n", true, true),
        ("root_null", "null\n", true, true),
        ("root_list", "- a\n", true, false),
        ("root_scalar", "abc\n", true, false),
        ("root_false", "false\n", true, false),
        ("root_flow_map", "{a: 1}\n", true, true),
        ("plain_map", "a: 1\nb: x\n", true, true),
        ("dup_top", "a: 1\na: 2\n", false, false),
        (
            "dup_nested",
            "cli:\n  impl: rust\n  impl: python\n",
            false,
            false,
        ),
        (
            "dup_cli",
            "cli:\n  impl: rust\ncli:\n  impl: python\n",
            false,
            false,
        ),
        ("dup_quoted", "a: 1\n'a': 2\n", false, false),
        ("dup_dq", "a: 1\n\"a\": 2\n", false, false),
        ("dup_escape", "\"\\x61\": 1\na: 2\n", false, false),
        ("dup_yes_true", "yes: 1\ntrue: 2\n", false, false),
        ("dup_y_Y", "y: 1\nY: 2\n", false, false),
        ("dup_on_On", "on: 1\nOn: 2\n", false, false),
        ("dup_1_true", "1: a\ntrue: b\n", false, false),
        ("dup_1_hex", "1: a\n0x1: b\n", false, false),
        ("dup_1_float", "1: a\n1.0: b\n", false, false),
        ("dup_octal", "83: a\n0123: b\n", false, false),
        ("dup_underscore", "1_000: a\n1000: b\n", false, false),
        ("dup_sexagesimal", "60: a\n1:00: b\n", false, false),
        ("dup_null", "~: a\nnull: b\n", false, false),
        ("dup_empty_key", ": a\n~: b\n", false, false),
        ("no_dup_1_str1", "1: a\n'1': b\n", true, true),
        ("dup_in_seq", "- a: 1\n  a: 2\n", false, false),
        ("dup_in_flow", "x: {a: 1, a: 2}\n", false, false),
        ("dup_flow_in_seq", "x: [{a: 1, a: 2}]\n", false, false),
        ("two_docs", "a: 1\n---\nb: 2\n", false, false),
        ("doc_end_marker", "a: 1\n...\n", true, false),
        ("doc_end_then_doc", "a: 1\n...\n---\nb: 2\n", false, false),
        ("anchor_alias", "a: &x 1\nb: *x\n", true, false),
        (
            "merge",
            "base: &b {x: 1}\nother:\n  <<: *b\n  y: 2\n",
            true,
            false,
        ),
        ("merge_plain_key", "<<: 1\n", false, false),
        ("value_key", "=: 1\n", true, false),
        ("tag_str", "a: !!str 1\n", true, false),
        ("tag_local", "a: !foo 1\n", false, false),
        ("tag_bang", "a: ! 1\n", true, false),
        ("tag_python", "a: !!python/name:os.system\n", false, false),
        ("cli_flow", "cli: {impl: rust}\n", true, true),
        ("cli_dq", "cli:\n  impl: \"rust\"\n", true, true),
        ("cli_sq", "cli:\n  impl: 'rust'\n", true, true),
        ("cli_folded", "cli:\n  impl: >-\n    rust\n", true, false),
        ("cli_literal", "cli:\n  impl: |-\n    rust\n", true, false),
        (
            "cli_literal_clip",
            "cli:\n  impl: |\n    rust\n",
            true,
            false,
        ),
        (
            "cli_multiline_plain",
            "cli:\n  impl: ru\n    st\n",
            true,
            false,
        ),
        (
            "cli_multiline_dq",
            "cli:\n  impl: \"ru\n    st\"\n",
            true,
            false,
        ),
        ("cli_escape", "cli:\n  impl: \"\\x72ust\"\n", true, true),
        ("cli_comment", "cli:\n  impl: rust # c\n", true, true),
        ("cli_tab_indent", "cli:\n\timpl: rust\n", false, false),
        ("tab_after_colon", "a:\t1\n", true, false),
        ("tab_after_dash", "-\ta\n", false, false),
        ("tab_before_comment", "a: 1\t# c\n", true, false),
        ("tab_in_plain", "a: x\ty\n", true, false),
        ("tab_in_dq", "a: \"x\ty\"\n", true, false),
        ("tab_in_sq", "a: 'x\ty'\n", true, false),
        ("tab_trailing", "a: 1\t\n", true, false),
        ("tab_blank_line", "a: 1\n\t\nb: 2\n", false, false),
        ("tab_in_literal", "a: |\n  x\ty\n", true, false),
        ("tab_literal_leading", "a: |\n  x\n\ty\n", false, false),
        ("tab_in_flow", "a: [1,\t2]\n", true, false),
        ("tab_after_key_space", "a :\t1\n", true, false),
        ("yaml12_directive", "%YAML 1.2\n---\na: 1\n", true, false),
        ("yaml11_directive", "%YAML 1.1\n---\na: 1\n", true, false),
        (
            "tag_directive",
            "%TAG !e! tag:example.com,2000:\n---\na: !e!x 1\n",
            false,
            false,
        ),
        ("complex_key", "? a\n: 1\n", true, true),
        ("seq_key", "[a, b]: 1\n", true, false),
        ("map_key", "{a: 1}: 2\n", false, false),
        ("bad_indent", "a: 1\n  b: 2\n", false, false),
        ("map_in_plain", "a: b: c\n", false, false),
        ("unicode_keys", "\u{e9}: 1\n\u{c9}: 2\n", true, true),
        ("ctrl_char", "a: \u{1}\n", false, false),
        ("ctrl_char_dq", "a: \"\u{1}\"\n", false, false),
        ("del_char", "a: x\u{7f}y\n", false, false),
        ("c1_char", "a: x\u{80}y\n", false, false),
        ("nel", "a: 1\u{85}b: 2\n", true, false),
        ("ls", "a: 1\u{2028}b: 2\n", true, false),
        ("ps", "a: 1\u{2029}b: 2\n", true, false),
        ("bom_inside", "a: x\u{feff}y\n", true, false),
        ("bom_start_text", "\u{feff}a: 1\n", true, true),
        ("nbsp", "a: x\u{a0}y\n", true, true),
        ("fffe", "a: x\u{fffe}y\n", false, false),
        ("astral", "a: x\u{1f600}y\n", true, true),
        ("crlf", "a: 1\r\nb: 2\r\n", true, true),
        ("cr_only", "a: 1\rb: 2\r", true, true),
        ("key_trailing_space", "a : 1\n", true, true),
        ("empty_value", "a:\n", true, true),
        ("trailing_comma", "a: [1, 2,]\n", true, true),
        ("flow_map_trailing_comma", "a: {b: 1,}\n", true, true),
        ("flow_key_no_value", "a: {b, c: 1}\n", true, true),
        ("flow_pair_in_seq", "a: [b: 1]\n", true, true),
        ("json_style", "a: {\"b\":1}\n", true, true),
        ("json_root", "{\"a\":1}\n", true, true),
        ("flow_multiline", "a: [1,\n  2]\n", true, false),
        ("flow_multiline_col0", "a: [1,\n2]\n", true, false),
        ("plain_bracket", "a: b]c\n", true, true),
        ("plain_brace", "a: b}c\n", true, true),
        ("plain_comma", "a: b,c\n", true, true),
        ("plain_start_bracket", "a: [b]c\n", false, false),
        ("plain_dash", "a: -\n", false, false),
        ("plain_dash_x", "a: -x\n", true, true),
        ("plain_q", "a: ?x\n", true, true),
        ("plain_colon", "a: :x\n", true, true),
        ("plain_colon_inside", "a: x:y\n", true, true),
        ("plain_colon_end", "a: x:\n", false, false),
        ("plain_at", "a: @x\n", false, false),
        ("plain_backtick", "a: `x\n", false, false),
        ("plain_hash_inside", "a: x#y\n", true, true),
        ("plain_percent", "a: %x\n", false, false),
        ("plain_pipe_inside", "a: x|y\n", true, true),
        ("plain_amp_inside", "a: x&y\n", true, true),
        ("plain_star_inside", "a: x*y\n", true, true),
        ("plain_bang_inside", "a: x!y\n", true, true),
        ("key_with_colon", "a:b: 1\n", true, true),
        ("url_key", "http://x: 1\n", true, true),
        ("dq_slash", "a: \"\\/\"\n", true, true),
        ("dq_tab_escape", "a: \"\\t\"\n", true, true),
        ("dq_literal_tab_escape", "a: \"\\\t\"\n", true, false),
        ("dq_space_escape", "a: \"\\ \"\n", true, true),
        ("dq_N", "a: \"\\N\"\n", true, true),
        ("dq_underscore", "a: \"\\_\"\n", true, true),
        ("dq_L", "a: \"\\L\"\n", true, true),
        ("dq_P", "a: \"\\P\"\n", true, true),
        ("dq_e", "a: \"\\e\"\n", true, true),
        ("dq_zero", "a: \"\\0\"\n", true, true),
        ("dq_a", "a: \"\\a\"\n", true, true),
        ("dq_v", "a: \"\\v\"\n", true, true),
        ("dq_u", "a: \"\\u0041\"\n", true, true),
        ("dq_U", "a: \"\\U00000041\"\n", true, true),
        ("dq_x", "a: \"\\x41\"\n", true, true),
        ("dq_bad", "a: \"\\q\"\n", false, false),
        ("dq_quote", "a: \"\\\"\"\n", true, true),
        ("dq_backslash", "a: \"\\\\\"\n", true, true),
        ("dq_newline_escape", "a: \"x\\\n  y\"\n", true, true),
        ("dq_surrogate", "a: \"\\ud800\"\n", true, false),
        ("dq_u_lower_hex", "a: \"\\u00e9\"\n", true, true),
        ("sq_escape", "a: 'it''s'\n", true, true),
        ("sq_multiline", "a: 'x\n  y'\n", true, true),
        (
            "long_key_1025",
            "kkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkk: 1\n",
            false,
            false,
        ),
        (
            "long_key_nested_1025",
            "a:\n  kkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkk: 1\n",
            false,
            false,
        ),
        (
            "long_key_nested_1024",
            "a:\n  kkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkk: 1\n",
            true,
            true,
        ),
        ("multiline_key", "\"a\n b\": 1\n", false, false),
        ("literal_indent_ind", "a: |2\n   x\n", true, true),
        ("literal_keep", "a: |+\n  x\n\n", true, true),
        (
            "literal_more_indented_first_empty",
            "a: |\n    \n  x\n",
            false,
            false,
        ),
        ("literal_comment_after", "a: | # c\n  x\n", true, true),
        (
            "folded_more_indented",
            "a: >\n  x\n    y\n  z\n",
            true,
            true,
        ),
        ("literal_empty", "a: |\nb: 1\n", true, true),
        ("seq_indentless", "a:\n- 1\n- 2\n", true, true),
        ("seq_nested", "a:\n  - - 1\n    - 2\n", true, true),
        ("seq_map_compact", "a:\n  - b: 1\n    c: 2\n", true, true),
        ("doc_start_inline", "--- a: 1\n", false, false),
        ("doc_start_scalar", "--- text\n", true, false),
        ("doc_start_map_after", "---\na: 1\n", true, true),
        ("doc_end_garbage", "a: 1\n... x\n", false, false),
        ("only_dots", "...\n", false, false),
        ("key_hash_no_space", "a#b: 1\n", true, true),
        ("value_hash_space", "a: #c\n", true, true),
        ("question_key_flow", "{? a : 1}\n", true, true),
        ("empty_flow", "a: {}\nb: []\n", true, true),
        ("nested_flow", "a: {b: [1, {c: d}]}\n", true, true),
        ("flow_map_dq_value_adjacent", "a: {b: \"c\"}\n", true, true),
        ("flow_adjacent_colon_value", "a: {\"b\":c}\n", true, true),
        ("plain_multiline_top", "a: x\n  y\nb: 1\n", true, true),
        ("plain_multiline_blank", "a: x\n\n  y\n", true, true),
        (
            "plain_multiline_comment",
            "a: x\n  # c\n  y\n",
            false,
            false,
        ),
        ("bool_keys_ok", "true: 1\nfalse: 2\n", true, true),
        ("int_keys_ok", "1: a\n2: b\n", true, true),
        ("str_keys_ok", "abc: 1\nAbc: 2\n", true, true),
        ("dup_float_forms", "1.5: a\n1.50: b\n", false, false),
        ("dup_inf", ".inf: a\n.Inf: b\n", false, false),
        (
            "dup_timestamp",
            "2001-01-01: a\n2001-1-1 00:00:00: b\n",
            true,
            false,
        ),
        ("dup_bin", "2: a\n0b10: b\n", false, false),
        ("key_NULL", "NULL: a\nNull: b\n", false, false),
        ("key_yes_str", "yes: a\n'yes': b\n", true, true),
        ("dup_bool_n", "n: a\nno: b\n", false, false),
        ("dup_bool_off_false", "off: a\nfalse: b\n", false, false),
        ("dup_0_false", "0: a\nfalse: b\n", false, false),
        ("dup_plus1", "1: a\n+1: b\n", false, false),
        ("dup_neg0", "0: a\n-0: b\n", false, false),
        ("dup_float_int", "2: a\n2.: b\n", false, false),
        ("dup_dot5", "0.5: a\n.5: b\n", false, false),
        ("dup_exp", "100.0: a\n1.0e+2: b\n", false, false),
        ("exp_no_dot", "1e2: a\n", true, false),
        ("nan_keys", ".nan: a\n.nan: b\n", false, false),
        ("cli_impl_int", "cli:\n  impl: 1\n", true, true),
        ("cli_impl_bool", "cli:\n  impl: yes\n", true, true),
        (
            "cli_families",
            "cli:\n  rust_families:\n    logs: rust\n    cron: python\n    x: 1\n",
            true,
            true,
        ),
        (
            "cli_families_bool_key",
            "cli:\n  rust_families:\n    on: rust\n",
            true,
            true,
        ),
        ("cli_list", "cli:\n  - impl\n", true, true),
        ("cli_str", "cli: rust\n", true, true),
        ("cli_null", "cli:\n", true, true),
        ("cli_env_ref", "cli:\n  impl: ${IMPL}\n", true, false),
        ("dup_key_case_unicode", "\u{212a}: 1\nK: 2\n", true, true),
        ("key_nfc_nfd", "e\u{301}: 1\n\u{e9}: 2\n", true, true),
        ("plain_trailing_spaces", "a: x   \n", true, true),
        (
            "indent_seq_in_map_less",
            "a:\n  b: 1\n c: 2\n",
            false,
            false,
        ),
        ("reserved_indicator_key", "@a: 1\n", false, false),
        ("plain_key_space_hash", "a #b: 1\n", true, false),
        ("explicit_key_seq", "? - a\n: 1\n", true, false),
        ("anchor_only", "a: &x\n", true, false),
        ("dup_after_quoted_value", "a: 'x'\na: y\n", false, false),
        ("cr_in_dq", "a: \"x\ry\"\n", true, false),
        ("empty_doc_comment_after_start", "--- # c\n", true, true),
        ("dq_key_plain_dup_space", "\"a \": 1\na: 2\n", true, true),
        (
            "big_int_keys",
            "123456789012345678901234567890: a\n",
            true,
            true,
        ),
        (
            "dup_big_int",
            "123456789012345678901234567890: a\n123_456789012345678901234567890: b\n",
            false,
            false,
        ),
        ("leading_zero_dec", "08: a\n8: b\n", true, false),
        ("leading_zero_09", "09: a\n", true, false),
        ("colon_space_in_dq_key", "\"a: b\": 1\n", true, true),
        ("key_only_space_colon", "a:  1\n", true, true),
        ("tab_indent_in_seq", "a:\n  -\tb\n", false, false),
        ("bare_dash_seq", "-\n", true, false),
        ("seq_of_empty", "a:\n  -\n  -\n", true, true),
        ("sq_blank_line", "a: 'x\n\n  y'\n", true, true),
        ("dq_blank_line", "a: \"x\n\n  y\"\n", true, true),
        ("plain_blank_space_line", "a: x\n  \n  y\n", true, true),
        ("literal_less_indent", "a: |\n x\n  y\n", true, true),
        ("folded_blank", "a: >\n x\n\n y\n", true, true),
        ("literal_strip_leading_blank", "a: |-\n\n  x\n", true, true),
        ("literal_ind1", "a: |1\n  x\n", true, true),
        ("literal_ind0", "a: |0\n x\n", false, false),
        ("literal_ind10", "a: |10\n          x\n", false, false),
        ("literal_bad_chomp", "a: |+-\n x\n", false, false),
        ("literal_comment_inside", "a: |\n  x\n # c\n", true, true),
        ("literal_col0", "a: |\nx\n", false, false),
        ("seq_literal", "- |\n x\n- y\n", true, false),
        ("seq_dash_nospace", "a:\n  - b\n  -c\n", false, false),
        ("explicit_keys_novalue", "? a\n? b\n", true, true),
        ("mixed_explicit", "a: b\n? c\n: d\n", true, true),
        ("indentless_then_key", "a:\n- b\nc: d\n", true, true),
        ("root_flow_seq", "[a, b]\n", true, false),
        ("root_flow_map2", "{a: b, c: [d, e]}\n", true, true),
        ("unterminated_flow_map", "a: {b: c\n", false, false),
        ("unterminated_flow_seq", "a: [b, c\n", false, false),
        ("unterminated_sq", "a: 'b\n", false, false),
        ("unterminated_dq", "a: \"b\n", false, false),
        ("map_then_seq", "a: b\n- c\n", false, false),
        ("seq_then_map", "- a\nb: c\n", false, false),
        ("tag_binary", "a: !!binary aGVsbG8=\n", true, false),
        (
            "comments_between",
            "a: b # comment\n# comment\nc: d\n",
            true,
            true,
        ),
        (
            "indented_comment",
            "a: b\n  # indented comment\nc: d\n",
            true,
            true,
        ),
        (
            "comment_before_nested",
            "a:\n  # comment\n  b: c\n",
            true,
            true,
        ),
        ("junk_after_sq", "a: 'x' y\n", false, false),
        ("junk_after_dq", "a: \"x\"y\n", false, false),
        ("plain_after_comment", "a: x # c\n  y\n", false, false),
        ("dash_then_more", "a: -\n  b\n", false, false),
        ("inline_seq_entry", "a: - b\n", false, false),
        ("inline_question", "a: ? b\n", false, false),
        ("flow_seq_as_key_inline", "a: [b]: c\n", false, false),
        ("flow_map_as_key_inline", "a: {b: c}: d\n", false, false),
        ("comment_after_colon", "a:  # c\n  b: 1\n", true, true),
        ("blank_lines", "a: b\n\n\nc: d\n", true, true),
        ("key_with_spaces", "key with spaces: v\n", true, true),
        ("dq_key_no_space", "\"a\":b\n", false, false),
        ("flow_plain_colon", "{a:b}\n", true, false),
        ("flow_seq_plain_colon", "[a:b]\n", true, false),
        ("flow_in_map_colon_seq", "a: [b:c]\n", true, false),
        ("flow_in_map_colon_map", "a: {b:c}\n", true, false),
        ("flow_empty_entry_seq", "a: [,]\n", false, false),
        ("flow_empty_entry_map", "a: {,}\n", false, false),
        ("flow_double_comma", "a: [b,,c]\n", false, false),
        ("second_empty_doc", "a: b\n---\n", false, false),
        ("doc_start_space", "--- \na: 1\n", true, true),
        ("doc_start_glued", "---a: 1\n", true, false),
        ("value_dashes", "a: ---\n", true, true),
        ("literal_dashes", "a: |\n  ---\n", true, true),
        ("literal_dots", "a: |\n  ...\n", true, true),
        ("folded_strip_blank", "a: >-\n  x\n\n  y\n", true, true),
        ("seq_extra_spaces", "-  a\n-   b\n", true, false),
        ("seq_nested_inline", "- - - a\n", true, false),
        ("seq_deep_indent", "a:\n    - b\n    - c\n", true, true),
        ("flow_nested_mix", "a: [b, {c: d, e: [f]}]\n", true, true),
        ("key_then_colon_next_line", "a\n: b\n", false, false),
        ("explicit_two_values", "? a\n: b\n: c\n", false, false),
        ("tag_null", "a: b\nb: !!null\n", true, false),
        ("tag_int", "a: !!int 1\n", true, false),
        ("directive_alone", "%YAML 1.1\na: 1\n", false, false),
        ("dup_sq_key", "a: 'x'\n'a': y\n", false, false),
        (
            "dup_escaped_unicode",
            "\"\\u00e9\": 1\n\u{e9}: 2\n",
            false,
            false,
        ),
        ("dup_hex_escape", "\"\\x41\": 1\nA: 2\n", false, false),
        ("dup_sq_dq_quote", "'a''b': 1\n\"a'b\": 2\n", false, false),
        ("dq_escaped_newline_only", "a: \"\\\n\"\n", true, true),
        (
            "dq_escaped_newline_space",
            "a: \"x\\\n  \\ y\"\n",
            true,
            true,
        ),
        ("flow_empty_value", "{a: , b: c}\n", true, true),
        ("junk_after_flow_seq", "a: [b, c]d\n", false, false),
        ("junk_after_flow_map", "a: {b: c}d\n", false, false),
        ("comment_unicode", "# \u{e9}\na: 1\n", true, true),
        ("value_hash_quoted", "a: '#'\n", true, true),
        ("value_empty_comment", "a: x #\n", true, true),
        ("value_hash_glued", "a: x#\n", true, true),
        ("literal_keep_trailing", "a: |\n  x\n\n\n", true, true),
        ("sq_then_colon", "a: 'b': c\n", false, false),
        ("seq_entry_map_next_line", "-\n  a: b\n", true, false),
        ("seq_map_then_seq", "- a: b\n  - c\n", false, false),
        ("seq_empty_then_map", "a:\n  -\n    b: c\n", true, true),
        ("ideographic_space_inside", "a: x\u{3000}y\n", true, true),
        (
            "ideographic_space_after_colon",
            "a:\u{3000}x\n",
            true,
            false,
        ),
        ("nbsp_after_colon", "a:\u{a0}x\n", true, false),
        ("nbsp_trailing", "a: x\u{a0}\n", true, true),
        (
            "cli_nested_quoted_keys",
            "\"cli\":\n  'impl': \"rust\"\n",
            true,
            true,
        ),
        (
            "cli_flow_families",
            "cli: {impl: rust, rust_families: {logs: python}}\n",
            true,
            true,
        ),
        (
            "cli_families_quoted_key",
            "cli:\n  rust_families:\n    \"logs\": rust\n",
            true,
            true,
        ),
        (
            "cli_impl_trailing_space_dq",
            "cli:\n  impl: \"rust \"\n",
            true,
            true,
        ),
        ("cli_impl_upper", "cli:\n  impl: Rust\n", true, true),
        ("cli_impl_null", "cli:\n  impl:\n", true, true),
        ("dup_cli_quoted", "cli: {}\n\"cli\": {}\n", false, false),
        ("dup_int_neg", "-5: a\n-5: b\n", false, false),
        ("neg_int_key", "-1001234: a\n", true, true),
        ("plus_zero_dup", "+0: a\n0: b\n", false, false),
        ("key_dot_start", ".env: a\n", true, false),
        ("key_dash_word", "-x: a\n", true, false),
        ("key_tilde_word", "~x: a\n", true, true),
        ("key_lt_word", "<x: a\n", true, true),
        ("key_eq_word", "=x: a\n", true, true),
        ("key_yes_prefix", "yesterday: a\nyes: b\n", true, true),
        ("key_null_prefix", "nullable: a\nnull: b\n", true, true),
        ("key_O_word", "Off: a\nOFF: b\n", false, false),
        ("empty_key_alone", ": a\n", false, false),
        ("flow_empty_key", "{: a}\n", false, false),
        ("explicit_empty_key", "?\n: a\n", true, false),
        ("explicit_then_plain_value", "? a\n: b\nc: d\n", true, true),
        ("value_only_colon_line", "a: b\n: c\n", false, false),
        ("flow_seq_empty_key_pair", "a: [: b]\n", false, false),
        ("explicit_key_flow", "a: {? b: c}\n", true, true),
        (
            "flow_question_in_map_value",
            "a:\n  b: {c: d? }\n",
            false,
            false,
        ),
        ("flow_question_in_seq", "b: [1? , 2]\n", false, false),
        (
            "flow_question_in_pair",
            "a: [b@x: rust@?xa]\n",
            false,
            false,
        ),
        ("flow_question_start_in_pair", "cli: [?x:]\n", true, false),
        ("flow_colon_start", "a: [:x]\n", false, false),
        ("flow_colon_start_in_map", "cli: {:a:b}\n", false, false),
        ("flow_glued_colon_map", "impl: {x y1:}\n", true, false),
        ("flow_glued_colon_seq", "b: [1:, 2]\n", true, false),
        ("flow_glued_colon_null", "impl: [~:]\n", true, false),
        ("flow_key_next_line", "logs: {c\n: d}\n", false, false),
        ("flow_block_indicator", "a: [1,>+ 2]\n", false, false),
        ("merge_value", "a: <<\n", false, false),
        ("value_value", "a: =\n", false, false),
        ("merge_in_seq", "a:\n  - <<\n", false, false),
        // Values YAML 1.1 resolves to a timestamp or a number that ruamel cannot build.
        (
            "date_out_of_range",
            "note: 2023-02-29\ncli:\n  impl: rust\n",
            false,
            false,
        ),
        ("date_valid", "a: 2024-02-29\n", true, false),
        ("date_month_13", "a: 2001-13-01\n", false, false),
        ("date_year_0", "a: 0000-01-01\n", false, false),
        ("date_in_flow_seq", "a: [2024-04-31]\n", false, false),
        (
            "time_hour_25",
            "last_run: 2001-12-14 25:00:00\n",
            false,
            false,
        ),
        ("time_hour_24_t", "a: 2001-12-14t24:00:00\n", false, false),
        (
            "time_minute_60_in_flow_map",
            "a: {b: 2001-12-14T23:60:00}\n",
            false,
            false,
        ),
        (
            "time_offset_25",
            "a: 2001-12-14t21:59:43.10-25:00\n",
            false,
            false,
        ),
        (
            "hex_no_digit",
            "cli:\n  rust_families:\n    logs: 0x_\n",
            false,
            false,
        ),
        ("bin_no_digit_signed", "a: -0b_\n", false, false),
        ("int_sign_underscore", "a: -_\n", false, false),
        ("int_plus_underscore_in_flow", "a: [+_]\n", false, false),
        ("float_dot_underscore", "a: ._\n", false, false),
        ("float_dot_underscore_exp", "a: ._e+1\n", false, false),
        ("plus_alone", "a: +\n", true, false),
        (
            "numbers",
            "a: 90\nb: 0.7\nc: -3\nd: 1_000\ne: 0x1F\nf: 1.5e3\ng: .5\nh: .inf\n",
            true,
            true,
        ),
        (
            "number_like_strings",
            "a: 1.2.3\nb: 0 9 * * *\nc: 127.0.0.1\nd: 2fa\ne: .env\n",
            true,
            true,
        ),
    ];
}
