//! The entry's own reading of the top-level command line.
//!
//! Python reads the same table from its real parser. `top_level_flags.json` is the entry's
//! copy, and a Python test fails when the two differ.

use std::collections::BTreeSet;
use std::ffi::OsString;

use serde::Deserialize;

/// The flags of the top-level parser. `-p` and `--profile` are not among them: Python strips
/// them before its parser runs.
#[derive(Debug, Deserialize)]
pub struct TopLevelFlags {
    /// Flags that always take a value.
    pub required: BTreeSet<String>,
    /// Flags that take a value when the next argument does not start with `-`.
    pub optional: BTreeSet<String>,
    /// Flags that take no value.
    pub switches: BTreeSet<String>,
}

impl TopLevelFlags {
    pub fn embedded() -> Self {
        serde_json::from_str(include_str!("top_level_flags.json"))
            .expect("top_level_flags.json is checked in and valid")
    }
}

/// A first argument that the launcher answers before any command is parsed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Switch {
    /// `--print-entry`: the entry answers it.
    PrintEntry,
    /// `--run-module` or `--print-runtime-command`: the Python launcher answers it.
    Python,
}

pub fn launcher_switch(args: &[OsString]) -> Option<Switch> {
    match args.first()?.to_str()? {
        "--print-entry" => Some(Switch::PrintEntry),
        "--run-module" | "--print-runtime-command" => Some(Switch::Python),
        _ => None,
    }
}

/// The first positional token of the command line.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Command<'a> {
    /// No command: the interactive chat.
    Bare,
    Token(&'a str),
    /// The entry cannot name the command with certainty.
    Uncertain,
}

/// Top-level flags after which the first positional token is not the command Python runs. Help
/// and version answer in its place, a one-shot prompt runs in its place, and Python joins the
/// words after a session flag into one session name by a command list of its own.
const NOT_THE_COMMAND: &[&str] = &[
    "-h",
    "--help",
    "-V",
    "--version",
    "-z",
    "--oneshot",
    "-c",
    "--continue",
    "-r",
    "--resume",
];

/// The token `command_argv` in `hermes_cli/_parser.py` finds, where Python's parser runs the same
/// command.
pub fn command<'a>(args: &'a [String], flags: &TopLevelFlags) -> Command<'a> {
    if (0..args.len()).any(|index| args[index] == "--args" && inside_mcp_add_args(args, index)) {
        return Command::Uncertain;
    }
    let mut profile_seen = false;
    let mut index = 0;
    while let Some(arg) = args.get(index) {
        if !arg.starts_with('-') {
            return Command::Token(arg);
        }
        match flag_width(arg, args.get(index + 1), flags, &mut profile_seen) {
            Some(width) => index += width,
            None => return Command::Uncertain,
        }
    }
    Command::Bare
}

/// How many arguments a flag before the command spans, or `None` when Python's parser may read
/// it otherwise.
fn flag_width(
    arg: &str,
    next: Option<&String>,
    flags: &TopLevelFlags,
    profile_seen: &mut bool,
) -> Option<usize> {
    let (name, inline) = match arg.split_once('=') {
        Some((name, _)) => (name, true),
        None => (arg, false),
    };
    if NOT_THE_COMMAND.contains(&name) {
        return None;
    }
    let takes_value = flags.required.contains(name) || flags.optional.contains(name);
    match next {
        _ if name == "--profile" || (name == "-p" && !inline) => {
            // Python strips one profile flag before its parser runs, and only one whose value its
            // scan accepts. Anything else reaches the parser, which rejects it.
            if std::mem::replace(profile_seen, true) {
                return None;
            }
            if inline {
                return Some(1);
            }
            next.and_then(|value| fold(value))
                .filter(|value| is_profile_id(value))
                .map(|_| 2)
        }
        _ if inline => takes_value.then_some(1),
        _ if flags.switches.contains(name) => Some(1),
        // `command_argv` takes a value that starts with `-`; Python's parser leaves it to the
        // next flag.
        Some(value) if takes_value && !value.starts_with('-') => Some(2),
        None if flags.optional.contains(name) => Some(1),
        _ => None,
    }
}

/// What `-p`, `--profile` or `--profile=` on the command line selects.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ProfileFlag {
    Absent,
    /// The normalised name.
    Named(String),
    /// Python would print an error, or the entry cannot tell.
    Undecided,
}

/// Mirrors `_scan_profile_flag` in `hermes_cli/main.py`, then checks the name as
/// `resolve_profile_env` does.
pub fn profile_flag(args: &[String], flags: &TopLevelFlags) -> ProfileFlag {
    let named = |raw: &str| profile_name(raw).map_or(ProfileFlag::Undecided, ProfileFlag::Named);
    let mut saw_command = false;
    let mut index = 0;
    while let Some(arg) = args.get(index) {
        if arg == "--" || (arg == "--args" && inside_mcp_add_args(args, index)) {
            break;
        }
        let next = args.get(index + 1);
        if let (Some(raw), "-p" | "--profile") = (next, arg.as_str()) {
            let Some(value) = fold(raw) else {
                return ProfileFlag::Undecided;
            };
            if is_profile_id(&value) {
                return named(raw);
            }
            // Python exits with an error here, except after a command word and for a value that
            // looks like another tool's option, where it stops scanning.
            if !saw_command && !raw.starts_with('-') && !raw.contains(':') {
                return ProfileFlag::Undecided;
            }
            break;
        }
        if let Some(raw) = arg.strip_prefix("--profile=") {
            return named(raw);
        }
        let takes_value = !arg.contains('=')
            && next.is_some_and(|next| {
                flags.required.contains(arg)
                    || (flags.optional.contains(arg) && !next.starts_with('-'))
            });
        saw_command |= !takes_value && !arg.starts_with('-');
        index += if takes_value { 2 } else { 1 };
    }
    ProfileFlag::Absent
}

/// `mcp add ... --args` passes the rest of the command line to the server it adds.
fn inside_mcp_add_args(args: &[String], index: usize) -> bool {
    let before = &args[..index];
    before
        .iter()
        .position(|arg| arg == "mcp")
        .is_some_and(|mcp| before[mcp + 1..].iter().any(|arg| arg == "add"))
}

/// The names `resolve_profile_env` refuses although they match the id pattern.
const RESERVED_PROFILE_NAMES: &[&str] = &["hermes", "test", "tmp", "root", "sudo"];

/// The profile `raw` names as Python resolves it, with `default` for the root, or `None` when
/// Python refuses it or the entry cannot tell.
pub(crate) fn profile_name(raw: &str) -> Option<String> {
    let name = fold(raw)?;
    (name == "default" || (is_profile_id(&name) && !RESERVED_PROFILE_NAMES.contains(&&*name)))
        .then_some(name)
}

/// `raw` stripped and case-folded as Python does it, when the result is plain ASCII. Python folds
/// other characters by Unicode rules, some of them into ASCII letters.
fn fold(raw: &str) -> Option<String> {
    let value = raw.trim_matches(|c| matches!(c, '\t'..='\r' | '\x1c'..='\x1f' | ' '));
    value.is_ascii().then(|| value.to_ascii_lowercase())
}

/// `PROFILE_ID_RE` in `hermes_constants.py`.
fn is_profile_id(name: &str) -> bool {
    let id_char = |byte: &u8| byte.is_ascii_lowercase() || byte.is_ascii_digit();
    match name.as_bytes() {
        [first, rest @ ..] if rest.len() < 64 => {
            id_char(first)
                && rest
                    .iter()
                    .all(|byte| id_char(byte) || matches!(byte, b'_' | b'-'))
        }
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The shape of the real table, with `--opt` for an optional-value flag that is not a
    /// session flag.
    fn flags() -> TopLevelFlags {
        let set = |names: &[&str]| names.iter().map(|name| (*name).to_owned()).collect();
        TopLevelFlags {
            required: set(&["-m", "--model", "-r", "--resume", "-z", "--oneshot"]),
            optional: set(&["-c", "--continue", "--opt"]),
            switches: set(&["--yolo", "-h", "--help", "-V", "--version"]),
        }
    }

    fn owned(args: &[&str]) -> Vec<String> {
        args.iter().map(|arg| (*arg).to_owned()).collect()
    }

    #[test]
    fn command_is_the_first_positional_token_after_known_flags() {
        let cases: &[(&[&str], Command)] = &[
            (&[], Command::Bare),
            (&["logs", "-f"], Command::Token("logs")),
            (&["--yolo", "logs"], Command::Token("logs")),
            (&["-m", "x", "logs"], Command::Token("logs")),
            (&["--model=x", "logs"], Command::Token("logs")),
            (&["-m=x", "logs"], Command::Token("logs")),
            (&["--opt", "x", "logs"], Command::Token("logs")),
            (&["--opt", "logs"], Command::Bare),
            (&["--opt"], Command::Bare),
            (&["--opt=x", "logs"], Command::Token("logs")),
            (&["-p", "work", "logs"], Command::Token("logs")),
            (&["--profile", " Work ", "logs"], Command::Token("logs")),
            (&["--profile=work", "logs"], Command::Token("logs")),
            (&["-p", "hermes", "logs"], Command::Token("logs")),
            (&["logs", "-p", "Bad Name"], Command::Token("logs")),
            (&["mcp", "list", "--args"], Command::Token("mcp")),
        ];
        for (args, expected) in cases {
            assert_eq!(command(&owned(args), &flags()), *expected, "{args:?}");
        }
    }

    #[test]
    fn command_is_uncertain_where_python_may_read_the_line_otherwise() {
        let cases: &[&[&str]] = &[
            // Not in the table, an abbreviation of a flag, or a value where none belongs.
            &["--unknown", "logs"],
            &["--mod", "x", "logs"],
            &["-", "logs"],
            &["--yolo=1", "logs"],
            // A value flag without its value, or with one that starts with `-`.
            &["-m"],
            &["-m", "-x", "logs"],
            &["--opt", "--yolo", "logs"],
            &["--", "logs"],
            // Help, version and one-shot run in place of the command; session flags join words.
            &["--version", "logs"],
            &["-h", "logs"],
            &["-z", "hi", "logs"],
            &["--oneshot=hi", "logs"],
            &["-c", "x", "logs"],
            &["-r", "a", "b", "logs"],
            // A profile flag Python does not strip reaches its parser.
            &["-p", "Bad Name", "logs"],
            &["-p", "café", "logs"],
            &["-p"],
            &["-p=work", "logs"],
            &["-p", "a", "-p", "b", "logs"],
            &["--profile=a", "--profile", "b", "logs"],
            &["mcp", "add", "x", "--args", "y"],
        ];
        for args in cases {
            assert_eq!(
                command(&owned(args), &flags()),
                Command::Uncertain,
                "{args:?}"
            );
        }
    }

    #[test]
    fn profile_flag_selects_what_python_selects() {
        let named = |name: &str| ProfileFlag::Named(name.to_owned());
        let cases: &[(&[&str], ProfileFlag)] = &[
            (&[], ProfileFlag::Absent),
            (&["logs"], ProfileFlag::Absent),
            (&["-p", "work"], named("work")),
            (&["--profile", " Work "], named("work")),
            (&["-p", "\u{b}work\u{1c}"], named("work")),
            (&["-p", "DEFAULT"], named("default")),
            (&["--profile=Work"], named("work")),
            (&["--profile=Default"], named("default")),
            // The scan reaches past the command word, and the first flag wins.
            (&["chat", "-p", "work"], named("work")),
            (&["-p", "work", "-p", "other"], named("work")),
            (&["-c", "-p", "work"], named("work")),
            // A value flag takes the next argument, whatever it is.
            (&["-m", "-p", "work"], ProfileFlag::Absent),
            // Values Python skips without a word, and the places its scan stops.
            (&["chat", "-p", "Bad Name"], ProfileFlag::Absent),
            (&["-p", "no:xdist"], ProfileFlag::Absent),
            (&["-p", "--flag"], ProfileFlag::Absent),
            (&["-p"], ProfileFlag::Absent),
            (&["--", "-p", "work"], ProfileFlag::Absent),
            (
                &["mcp", "add", "x", "--args", "docker", "--profile", "work"],
                ProfileFlag::Absent,
            ),
            // Python exits with an error.
            (&["-p", "Bad Name", "chat"], ProfileFlag::Undecided),
            (&["-m", "chat", "-p", "Bad Name"], ProfileFlag::Undecided),
            (&["-p", "hermes"], ProfileFlag::Undecided),
            (&["--profile="], ProfileFlag::Undecided),
            (&["--profile=Bad Name"], ProfileFlag::Undecided),
            (&["--profile=hermes"], ProfileFlag::Undecided),
            // Python folds non-ASCII text by Unicode rules.
            (&["-p", "café"], ProfileFlag::Undecided),
            (&["chat", "-p", "\u{212a}ate"], ProfileFlag::Undecided),
        ];
        for (args, expected) in cases {
            assert_eq!(profile_flag(&owned(args), &flags()), *expected, "{args:?}");
        }
    }

    #[test]
    fn profile_names_follow_the_id_pattern() {
        let longest = "a".repeat(64);
        let too_long = "a".repeat(65);
        let cases: &[(&str, Option<&str>)] = &[
            ("work", Some("work")),
            (" Work_2-x\n", Some("work_2-x")),
            ("9lives", Some("9lives")),
            ("dEfAuLt", Some("default")),
            (&longest, Some(&longest)),
            (&too_long, None),
            ("", None),
            ("-work", None),
            ("_work", None),
            ("wo rk", None),
            ("wo.rk", None),
            ("root", None),
            ("sudo", None),
            ("test", None),
            ("tmp", None),
        ];
        for (raw, expected) in cases {
            assert_eq!(profile_name(raw).as_deref(), *expected, "{raw:?}");
        }
    }
}
