//! Whether a command writes outside the conversation's scratch folder, builds or installs.
//!
//! Where Landlock cannot confine the terminal, this is the stand-in: the person is asked before such
//! a command runs. Like the rest of `command` it reads the command text, so it is a net under the
//! model's mistakes, not a security boundary.

use super::scan::{command_starts, read_word, skip_space, strip_word_syntax};
use super::words::{command_words, redirection_len};

#[rustfmt::skip]
const WRITERS: &[&str] = &[
    "cp", "mv", "rm", "rmdir", "mkdir", "touch", "tee", "ln", "chmod",
    "chown", "chgrp", "dd", "install", "truncate", "rsync", "unlink", "shred", "mkfifo",
];
#[rustfmt::skip]
const BUILDERS: &[&str] = &[
    "make", "cmake", "ninja", "gcc", "cc", "clang", "g++", "c++", "rustc", "javac",
];
#[rustfmt::skip]
const SUBCOMMANDS: &[(&[&str], &[&str])] = &[
    (&["git"], &["clone", "init", "commit", "checkout", "switch", "restore", "pull", "merge", "rebase", "reset", "stash", "apply", "add", "push", "am", "cherry-pick"]),
    (&["cargo"], &["build", "b", "install", "run", "r", "test", "t"]),
    (&["go"], &["build", "install", "get", "run", "test"]),
    (&["npm", "pnpm", "yarn", "bun"], &["install", "i", "add", "ci", "build", "run"]),
    (&["pip", "pip3", "pipx"], &["install"]),
    (&["uv"], &["pip", "sync", "add", "tool"]),
    (&["apt", "apt-get", "brew", "dnf", "yum", "gem", "port"], &["install"]),
];

pub(super) fn leaves(text: &str, scratch: &str) -> bool {
    let runs: Vec<usize> = command_words(text).into_iter().map(|(s, _)| s).collect();
    command_starts(text)
        .into_iter()
        .any(|s| command_leaves(text, s, &runs, scratch))
}

fn command_leaves(text: &str, start: usize, runs: &[usize], scratch: &str) -> bool {
    let (mut words, mut pos) = (Vec::new(), start);
    while pos < text.len() {
        let at = skip_space(text, pos);
        if let Some((len, op)) = redirection(&text[at..]) {
            let (ws, we) = read_word(text, at + len);
            pos = we;
            let target = strip_word_syntax(&text[ws..we]);
            if writes(op, &target) && !inside(&target, scratch) {
                return true;
            }
            continue;
        }
        let (ws, we) = read_word(text, at);
        if ws == we || text[ws..].starts_with('#') {
            break;
        }
        pos = we;
        words.push((ws, strip_word_syntax(&text[ws..we])));
    }
    let Some(run) = words.iter().rposition(|(at, _)| runs.contains(at)) else {
        return false;
    };
    let args: Vec<&str> = words[run + 1..].iter().map(|(_, w)| w.as_str()).collect();
    let name = words[run].1.rsplit('/').next().unwrap_or_default();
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
        .is_some_and(|(_, subs)| subcommand(&args).is_some_and(|s| subs.contains(&s)))
}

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

/// `>&` duplicates a descriptor (`2>&1`, `>&-`) unless it names a file.
fn writes(op: &str, target: &str) -> bool {
    match op {
        ">" | ">>" | ">|" => !target.is_empty(),
        ">&" => !target.bytes().all(|b| b.is_ascii_digit() || b == b'-'),
        _ => false,
    }
}

/// The first argument that is not an option, nor the value of git's `-C` or `-c`.
fn subcommand<'a>(args: &[&'a str]) -> Option<&'a str> {
    let mut it = args.iter().copied();
    while let Some(arg) = it.next() {
        match arg {
            "-C" | "-c" => {
                it.next();
            }
            _ if arg.starts_with(['-', '+']) => {}
            _ => return Some(arg),
        }
    }
    None
}

fn any_outside(args: &[&str], scratch: &str) -> bool {
    args.iter()
        .any(|a| !a.starts_with('-') && !inside(a, scratch))
}

/// A null/descriptor device or path under `scratch`/`TMPDIR` stays inside; a relative path is outside.
fn inside(word: &str, scratch: &str) -> bool {
    if word == "/dev/null" || word.starts_with("/dev/fd/") {
        return true;
    }
    let roots = [scratch, "$TMPDIR", "${TMPDIR}"];
    !word.split('/').any(|p| p == "..")
        && roots.iter().any(|r| {
            word.strip_prefix(r)
                .is_some_and(|s| s.is_empty() || s.starts_with('/'))
        })
}
