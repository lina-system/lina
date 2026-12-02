//! Whether a command writes outside the conversation's scratch folder, builds or installs.
//!
//! Where Landlock cannot confine the terminal, this is the stand-in: the person is asked before such
//! a command runs. Like the rest of `danger` it reads the command text, so it is a net under the
//! model's mistakes, not a security boundary.

use super::scan::{command_starts, read_word, skip_space, strip_word_syntax};
use super::words::{is_assignment, redirection_len};

/// Commands that write to every path argument.
const WRITERS: &[&str] = &[
    "cp", "mv", "rm", "rmdir", "mkdir", "touch", "tee", "ln", "chmod", "chown", "chgrp", "dd",
    "install", "truncate", "rsync", "unlink", "shred", "mkfifo",
];
/// Compilers and build drivers: whatever their arguments, they write and run.
const BUILDERS: &[&str] = &[
    "make", "cmake", "ninja", "gcc", "cc", "clang", "g++", "c++", "rustc", "javac",
];
/// Commands that write only for some subcommands.
const SUBCOMMANDS: &[(&[&str], &[&str])] = &[
    (
        &["git"],
        &[
            "clone",
            "init",
            "commit",
            "checkout",
            "switch",
            "restore",
            "pull",
            "merge",
            "rebase",
            "reset",
            "stash",
            "apply",
            "add",
            "push",
            "am",
            "cherry-pick",
        ],
    ),
    (
        &["cargo"],
        &["build", "b", "install", "run", "r", "test", "t"],
    ),
    (&["go"], &["build", "install", "get", "run", "test"]),
    (
        &["npm", "pnpm", "yarn", "bun"],
        &["install", "i", "add", "ci", "build", "run"],
    ),
    (&["pip", "pip3", "pipx"], &["install"]),
    (&["uv"], &["pip", "sync", "add", "tool"]),
    (
        &["apt", "apt-get", "brew", "dnf", "yum", "gem", "port"],
        &["install"],
    ),
];

/// Whether any command in `text` redirects output, or runs a writer, builder or installer, outside
/// `scratch`.
pub(super) fn leaves(text: &str, scratch: &str) -> bool {
    command_starts(text)
        .into_iter()
        .any(|start| command_leaves(text, start, scratch))
}

/// One command: its output redirections as the walk meets them, then its words as a whole.
fn command_leaves(text: &str, start: usize, scratch: &str) -> bool {
    let mut words = Vec::new();
    let mut pos = start;
    while pos < text.len() {
        let at = skip_space(text, pos);
        if let Some((len, op)) = redirection(&text[at..]) {
            let (word_start, word_end) = read_word(text, at + len);
            pos = word_end;
            let target = strip_word_syntax(&text[word_start..word_end]);
            if writes(op, &target) && !inside(&target, scratch) {
                return true;
            }
            continue;
        }
        let (word_start, word_end) = read_word(text, at);
        if word_start == word_end || text[word_start..].starts_with('#') {
            break;
        }
        pos = word_end;
        words.push(strip_word_syntax(&text[word_start..word_end]));
    }
    words_leave(&words, scratch)
}

/// The length and bare operator (`>`, `>>`, `>&`, `<<`, ...) of a redirection at the start of `text`,
/// without its leading file descriptor. `&>` is `>` to both streams.
fn redirection(text: &str) -> Option<(usize, &str)> {
    if let Some(rest) = text.strip_prefix("&>") {
        return Some((2 + usize::from(rest.starts_with('>')), ">"));
    }
    let len = redirection_len(text)?;
    Some((
        len,
        text[..len].trim_start_matches(|c: char| c.is_ascii_digit()),
    ))
}

/// Whether a redirection with this operator creates or truncates `target`. `>&` duplicates a
/// descriptor (`2>&1`, `>&-`) unless it names a file.
fn writes(op: &str, target: &str) -> bool {
    match op {
        ">" | ">>" | ">|" => !target.is_empty(),
        ">&" => !target.bytes().all(|b| b.is_ascii_digit() || b == b'-'),
        _ => false,
    }
}

/// The command's words, past `NAME=value` assignments and `sudo`, against the tables.
fn words_leave(words: &[String], scratch: &str) -> bool {
    let mut words = words
        .iter()
        .map(String::as_str)
        .skip_while(|w| is_assignment(w));
    let Some(first) = words.next() else {
        return false;
    };
    let (name, args): (&str, Vec<&str>) = if basename(first) == "sudo" {
        let mut rest = words.skip_while(|w| w.starts_with('-'));
        (rest.next().map_or("", basename), rest.collect())
    } else {
        (basename(first), words.collect())
    };
    if BUILDERS.contains(&name) {
        return true;
    }
    if name == "sed" {
        return args
            .iter()
            .any(|a| a.starts_with("-i") || *a == "--in-place")
            && any_outside(&args, scratch);
    }
    if WRITERS.contains(&name) {
        return any_outside(&args, scratch);
    }
    SUBCOMMANDS
        .iter()
        .find(|(names, _)| names.contains(&name))
        .is_some_and(|(_, subcommands)| subcommand(&args).is_some_and(|s| subcommands.contains(&s)))
}

fn basename(word: &str) -> &str {
    word.rsplit('/').next().unwrap_or_default()
}

/// The first argument that is not an option, nor the value of git's `-C` or `-c`.
fn subcommand<'a>(args: &[&'a str]) -> Option<&'a str> {
    let mut args = args.iter().copied();
    while let Some(arg) = args.next() {
        match arg {
            "-C" | "-c" => {
                args.next();
            }
            _ if arg.starts_with(['-', '+']) => {}
            _ => return Some(arg),
        }
    }
    None
}

fn any_outside(args: &[&str], scratch: &str) -> bool {
    args.iter()
        .any(|arg| !arg.starts_with('-') && !inside(arg, scratch))
}

/// Whether a path word stays in the scratch folder, as far as its text shows: a null or descriptor
/// device, or a path under `scratch` or the shell's `TMPDIR`, which is the scratch folder. A
/// relative path is outside, as the shell's directory is not known here.
fn inside(word: &str, scratch: &str) -> bool {
    if word == "/dev/null" || word.starts_with("/dev/fd/") {
        return true;
    }
    !word.split('/').any(|part| part == "..")
        && [scratch, "$TMPDIR", "${TMPDIR}"].iter().any(|root| {
            word.strip_prefix(root)
                .is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
        })
}
