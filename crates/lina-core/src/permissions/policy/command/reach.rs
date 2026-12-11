//! What a command deletes or writes over, read from its text, so the core can keep a copy before it runs (lina#609).
//!
//! Like the rest of `command` it reads text and runs nothing. Each list may name more than the command touches (a
//! `find` root, every operand of `sed -i`): the keeper keeps only what exists, and keeping more costs only room.
//! What no word names (a variable, `xargs` fed by an unknown command) is said by `unnamed`.

use super::scan::{command_starts, read_word, skip_space, strip_word_syntax};
use super::words::{command_words, redirection_len, shell_payloads};

#[derive(Debug, Default, PartialEq, Eq)]
pub struct Reach {
    /// Paths the command deletes.
    pub removes: Vec<String>,
    /// What `ls` hands to `xargs rm`: a file as named, a folder by its entries, named bare where the command runs.
    pub lists: Vec<String>,
    /// Files the command writes over in place or replaces.
    pub replaces: Vec<String>,
    /// `cp`, `mv` and `install`: the sources and the destination, whose kind on disk says what is written over. No
    /// sources (`-T`) means the destination itself is written over, a folder included.
    pub copies: Vec<(Vec<String>, String)>,
    /// `git clean`: the folder of `-C` and the arguments after `clean`, for a dry run that names what it deletes.
    pub cleans: Vec<(Option<String>, Vec<String>)>,
    /// `git reset --hard` and `git checkout`, which may drop uncommitted changes: the folder of `-C` and the arguments
    /// after the subcommand, whose first operand may name the commit it writes out.
    pub resets: Vec<(Option<String>, Vec<String>)>,
    /// Folders `cd` goes to, against which a relative path may resolve as well.
    pub dirs: Vec<String>,
    /// It deletes or writes over something no word names.
    pub unnamed: bool,
}

impl Reach {
    pub fn is_empty(&self) -> bool {
        self.removes.is_empty()
            && self.lists.is_empty()
            && self.replaces.is_empty()
            && self.copies.is_empty()
            && self.cleans.is_empty()
            && self.resets.is_empty()
            && !self.unnamed
    }
}

/// Variables the keeper resolves itself; any other `$` makes a word unnamed.
const KNOWN: [&str; 4] = ["$HOME", "${HOME}", "$TMPDIR", "${TMPDIR}"];

pub fn reach(command: &str) -> Reach {
    let mut reach = Reach::default();
    let mut pending = vec![command.to_owned()];
    while let Some(text) = pending.pop() {
        pending.extend(shell_payloads(&text));
        let runs: Vec<usize> = command_words(&text).into_iter().map(|(s, _)| s).collect();
        let mut before: Option<Vec<String>> = None;
        for start in command_starts(&text) {
            let piped = {
                let lead = text[..start].trim_end();
                lead.ends_with('|') && !lead.ends_with("||")
            };
            let words = simple(&text, start, &runs, &mut reach);
            let producer = if piped { before.take() } else { None };
            if let Some(words) = &words {
                one(words, producer.as_deref(), &mut reach);
            }
            before = words;
        }
    }
    reach
}

/// The words of the simple command at `start`, from its program on; its redirections that write go to `replaces`.
fn simple(text: &str, start: usize, runs: &[usize], reach: &mut Reach) -> Option<Vec<String>> {
    let (mut words, mut pos) = (Vec::new(), start);
    while pos < text.len() {
        let at = skip_space(text, pos);
        if let Some(len) = redirection(&text[at..]) {
            let (ws, we) = read_word(text, at + len);
            pos = we;
            let op = text[at..at + len].trim_start_matches(|c: char| c.is_ascii_digit());
            let target = strip_word_syntax(&text[ws..we]);
            if matches!(op, ">" | ">>" | ">|" | "&>" | "&>>") && !target.starts_with("/dev/") {
                name(target, &mut reach.replaces, &mut reach.unnamed);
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
    let run = words.iter().rposition(|(at, _)| runs.contains(at))?;
    Some(words.into_iter().skip(run).map(|(_, w)| w).collect())
}

fn redirection(text: &str) -> Option<usize> {
    match text.strip_prefix("&>") {
        Some(rest) => Some(2 + usize::from(rest.starts_with('>'))),
        None => redirection_len(text),
    }
}

fn one(words: &[String], producer: Option<&[String]>, reach: &mut Reach) {
    let program = words[0].rsplit('/').next().unwrap_or_default();
    let args = &words[1..];
    match program {
        "rm" | "unlink" => {
            for w in operands(args, &[]) {
                name(w, &mut reach.removes, &mut reach.unnamed);
            }
        }
        "find" if deletes(args) => {
            for w in find_roots(args).into_iter().chain(exec_rm_operands(args)) {
                name(w, &mut reach.removes, &mut reach.unnamed);
            }
        }
        "xargs" if args.iter().any(|a| a == "rm" || a.ends_with("/rm")) => {
            xargs_rm(args, producer, reach)
        }
        "tee" => {
            for w in operands(args, &[]) {
                name(w, &mut reach.replaces, &mut reach.unnamed);
            }
        }
        "sed" | "perl" | "ruby" if in_place(program, args) => {
            for w in operands(args, &["-e", "-f", "-E", "-I", "-M", "-l"]) {
                name(w, &mut reach.replaces, &mut reach.unnamed);
            }
        }
        "cp" | "mv" | "install" => copies(args, reach),
        "cd" | "pushd" => match operands(args, &[]).next() {
            None => reach.dirs.push("~".to_owned()),
            Some(dir) if named(dir) && dir != "-" => change_dir(dir, reach),
            Some(_) => reach.unnamed = true,
        },
        "popd" => reach.unnamed = true,
        "git" => git(args, reach),
        _ => {}
    }
}

/// What `xargs rm` deletes: the roots of a `find`, or the words an `ls`, `echo` or `printf` prints, split at blanks as
/// xargs splits them. Any other input, or an xargs that splits its input another way, is unnamed.
fn xargs_rm(args: &[String], producer: Option<&[String]>, reach: &mut Reach) {
    // The operands written after `rm` are deleted along with what the input adds.
    let fixed = args
        .iter()
        .position(|a| a.rsplit('/').next() == Some("rm"))
        .map_or(&[][..], |at| &args[at + 1..]);
    for w in operands(fixed, &[]) {
        name(w, &mut reach.removes, &mut reach.unnamed);
    }
    let Some([program, rest @ ..]) = producer else {
        reach.unnamed = true;
        return;
    };
    let program = program.rsplit('/').next().unwrap_or_default();
    if program == "find" {
        for w in find_roots(rest) {
            name(w, &mut reach.removes, &mut reach.unnamed);
        }
        return;
    }
    let options = args
        .iter()
        .take_while(|a| a.rsplit('/').next() != Some("rm"));
    let splits_at_blanks =
        !options
            .filter_map(|a| a.strip_prefix('-'))
            .any(|o| match o.strip_prefix('-') {
                Some(long) => [
                    "null",
                    "delimiter",
                    "replace",
                    "max-lines",
                    "arg-file",
                    "eof",
                ]
                .iter()
                .any(|l| long.split('=').next() == Some(l)),
                None => o.chars().any(|c| "0dIiLlaEe".contains(c)),
            });
    let flags: Vec<&str> = rest
        .iter()
        .take_while(|a| a.starts_with('-') && *a != "-")
        .map(String::as_str)
        .collect();
    let printed: Option<Vec<&str>> = match program {
        "echo" if flags.iter().all(|f| *f == "-n") => Some(operands(rest, &[]).collect()),
        "printf" => match operands(rest, &[]).collect::<Vec<_>>().split_first() {
            Some((format, words)) if ["%s\\n", "%s "].contains(format) && flags.is_empty() => {
                Some(words.to_vec())
            }
            _ => None,
        },
        "ls" if flags
            .iter()
            .all(|f| f.chars().skip(1).all(|c| "1dAa".contains(c))) =>
        {
            let words: Vec<&str> = operands(rest, &[]).collect();
            if !flags.iter().any(|f| f.contains('d')) {
                // A folder's entries come out bare, so rm takes them where the command runs.
                for w in if words.is_empty() { vec!["."] } else { words } {
                    name(w, &mut reach.lists, &mut reach.unnamed);
                }
                return;
            }
            Some(words)
        }
        _ => None,
    };
    match printed {
        Some(words) if splits_at_blanks && !words.iter().any(|w| w.contains(['\\', '\'', '"'])) => {
            for w in words.iter().flat_map(|w| w.split_whitespace()) {
                name(w, &mut reach.removes, &mut reach.unnamed);
            }
        }
        _ => reach.unnamed = true,
    }
}

/// The most folders `cd` may name in one command before what it changes counts as unnamed.
const MOST_DIRS: usize = 16;

/// A relative `cd` may follow any earlier one, so it is joined to each of them as well as taken alone.
fn change_dir(dir: &str, reach: &mut Reach) {
    let relative = !dir.starts_with(['/', '~', '$']);
    let joined: Vec<String> = if relative {
        reach
            .dirs
            .iter()
            .map(|d| format!("{}/{dir}", d.trim_end_matches('/')))
            .collect()
    } else {
        Vec::new()
    };
    for d in std::iter::once(dir.to_owned()).chain(joined) {
        if !reach.dirs.contains(&d) {
            reach.dirs.push(d);
        }
    }
    if reach.dirs.len() > MOST_DIRS {
        reach.unnamed = true;
    }
}

fn deletes(args: &[String]) -> bool {
    args.iter().any(|a| a == "-delete")
        || args.windows(2).any(|w| {
            ["-exec", "-execdir", "-ok", "-okdir"].contains(&w[0].as_str())
                && w[1].rsplit('/').next() == Some("rm")
        })
}

/// The operands an `-exec rm` of `find` names itself, besides the `{}` it is handed: deleted wherever they are.
fn exec_rm_operands(args: &[String]) -> Vec<&str> {
    let mut found = Vec::new();
    for (at, w) in args.windows(2).enumerate() {
        if ["-exec", "-execdir", "-ok", "-okdir"].contains(&w[0].as_str())
            && w[1].rsplit('/').next() == Some("rm")
        {
            let action = args[at + 2..]
                .iter()
                .take_while(|a| !matches!(a.as_str(), ";" | "\\;" | "+"));
            found.extend(operands_of(action));
        }
    }
    found
}

fn operands_of<'a>(words: impl Iterator<Item = &'a String>) -> impl Iterator<Item = &'a str> {
    words
        .filter(|a| !a.starts_with('-') && !a.contains("{}"))
        .map(String::as_str)
}

/// The paths before `find`'s expression; none means the folder it runs in.
fn find_roots(args: &[String]) -> Vec<&str> {
    let mut roots: Vec<&str> = args
        .iter()
        .skip_while(|a| ["-H", "-L", "-P"].contains(&a.as_str()))
        .take_while(|a| !a.starts_with(['-', '(', '!']))
        .map(String::as_str)
        .collect();
    if roots.is_empty() {
        roots.push(".");
    }
    roots
}

fn in_place(program: &str, args: &[String]) -> bool {
    args.iter().any(|a| match program {
        "sed" => {
            a.starts_with("-i")
                || a.starts_with("--in-place")
                || (a.starts_with('-')
                    && !a.starts_with("--")
                    && a.contains('i')
                    && !a.contains('e'))
        }
        _ => {
            a.starts_with('-')
                && !a.starts_with("--")
                && a[1..].starts_with(|c: char| c.is_ascii_alphabetic())
                && a.split(['e', 'M', 'I'])
                    .next()
                    .is_some_and(|f| f.contains('i'))
        }
    })
}

/// Words that are not options, nor the value of an option in `with_value`; all of them after `--`.
fn operands<'a>(args: &'a [String], with_value: &'a [&str]) -> impl Iterator<Item = &'a str> {
    let (mut done, mut skip) = (false, false);
    args.iter().filter_map(move |a| {
        if std::mem::take(&mut skip) {
            return None;
        }
        if done || !a.starts_with('-') || a == "-" {
            return Some(a.as_str());
        }
        if a == "--" {
            done = true;
        }
        skip = with_value.contains(&a.as_str());
        None
    })
}

fn copies(args: &[String], reach: &mut Reach) {
    // `-T` writes the source over the destination itself, never into it.
    let mut whole = false;
    let mut target = None;
    let mut rest = Vec::new();
    let mut it = args.iter();
    let mut done = false;
    while let Some(a) = it.next() {
        match a.as_str() {
            _ if done || !a.starts_with('-') => rest.push(a.as_str()),
            "--" => done = true,
            "-t" => target = it.next().map(String::as_str),
            "--no-target-directory" => whole = true,
            _ if !a.starts_with("--") && a.contains('T') => whole = true,
            "-S" | "-m" | "-o" | "-g" => {
                it.next();
            }
            _ => {
                if let Some(dir) = a.strip_prefix("--target-directory=") {
                    target = Some(dir);
                }
            }
        }
    }
    let (sources, dest) = match target {
        Some(dir) => (rest, dir),
        None => match rest.split_last() {
            Some((dest, sources)) if !sources.is_empty() => (sources.to_vec(), *dest),
            _ => return,
        },
    };
    if !named(dest) || !sources.iter().all(|s| named(s)) {
        reach.unnamed = true;
        return;
    }
    // No sources stands for the destination itself.
    let sources = if whole { Vec::new() } else { sources };
    reach.copies.push((
        sources.into_iter().map(str::to_owned).collect(),
        dest.to_owned(),
    ));
}

fn git(args: &[String], reach: &mut Reach) {
    let (mut dir, mut i) = (None, 0);
    while let Some(a) = args.get(i) {
        match a.as_str() {
            "-C" => {
                dir = args.get(i + 1).cloned();
                i += 2;
            }
            "-c" | "--git-dir" | "--work-tree" | "--namespace" => i += 2,
            _ if a.starts_with('-') => i += 1,
            _ => break,
        }
    }
    if dir.as_deref().is_some_and(|d| !named(d)) {
        reach.unnamed = true;
        return;
    }
    let Some(sub) = args.get(i) else { return };
    let rest = &args[i + 1..];
    let short = |c: char| {
        rest.iter()
            .any(|a| a.starts_with('-') && !a.starts_with("--") && a.contains(c))
    };
    match sub.as_str() {
        "clean" if short('f') || rest.iter().any(|a| a == "--force") => {
            reach.cleans.push((dir, rest.to_vec()))
        }
        "reset"
            if rest
                .iter()
                .any(|a| a.len() >= 3 && "--hard".starts_with(a.as_str())) =>
        {
            reach.resets.push((dir, rest.to_vec()))
        }
        "checkout"
            if !rest
                .iter()
                .any(|a| ["-b", "-B", "--orphan"].contains(&a.as_str())) =>
        {
            reach.resets.push((dir, rest.to_vec()))
        }
        _ => {}
    }
}

/// Whether the keeper can tell the path a word names: no substitution, no variable it does not know, no braces, no
/// other user's `~name`.
fn named(word: &str) -> bool {
    if word.starts_with('~') && word != "~" && !word.starts_with("~/") {
        return false;
    }
    let rest = KNOWN
        .iter()
        .find_map(|k| word.strip_prefix(k))
        .unwrap_or(word);
    !rest.contains(['$', '`']) && !(rest.contains('{') && rest.contains(','))
}

fn name(word: impl Into<String>, list: &mut Vec<String>, unnamed: &mut bool) {
    let word = word.into();
    if word.is_empty() {
        return;
    }
    if named(&word) {
        if !list.contains(&word) {
            list.push(word);
        }
    } else {
        *unnamed = true;
    }
}

#[cfg(test)]
#[rustfmt::skip]
mod tests {
    use super::*;

    fn v(words: &[&str]) -> Vec<String> { words.iter().map(|w| (*w).to_owned()).collect() }

    #[test]
    fn each_delete_form_names_what_it_deletes() {
        for (text, removes) in [
            ("rm -rf build dist", &["build", "dist"][..]),
            ("rm notes.txt", &["notes.txt"]),
            ("sudo rm -r -- -odd /srv/app/data", &["-odd", "/srv/app/data"]),
            ("rm -rf ~/projects/site", &["~/projects/site"]),
            ("rm -rf \"$HOME/old cache\"", &["$HOME/old cache"]),
            ("find /var/log/app -name '*.log' -delete", &["/var/log/app"]),
            ("find . -type d -name __pycache__ -exec rm -rf {} +", &["."]),
            ("find -name '*.o' -delete", &["."]),
            ("find build -name '*.o' -print0 | xargs -0 rm", &["build"]),
            ("cd /srv && bash -c 'rm -rf old'", &["old"]),
            ("echo 'a b' | xargs rm", &["a", "b"]),
            ("echo a | xargs rm b", &["b", "a"]), ("find build -name '*.o' -exec rm {} keep.lock \\;", &["build", "keep.lock"]), ("find build -name '*.o' | xargs rm -f keep.lock", &["keep.lock", "build"]),
            ("printf '%s\\n' a 'b c' | xargs -r rm -f", &["a", "b", "c"]),
            ("ls -d /srv/app/*.tmp | xargs rm", &["/srv/app/*.tmp"]),
        ] {
            let r = reach(text);
            assert_eq!(r.removes, v(removes), "{text}");
            assert!(!r.unnamed, "{text}");
        }
        assert_eq!(reach("ls data /srv/app/*.tmp | xargs rm -f").lists, v(&["data", "/srv/app/*.tmp"]));
        assert_eq!(reach("ls | xargs rm").lists, v(&["."]));
        for text in ["echo -e 'a\\nb' | xargs rm", "echo a | xargs -0 rm", "echo a | xargs -I{} rm {}", "printf '%s,' a b | xargs rm",
                     "ls -l | xargs rm", "cat list | xargs rm", "echo 'a\\ b' | xargs rm"] {
            assert!(reach(text).unnamed, "{text}");
        }
        assert_eq!(reach("cd /srv && rm -rf old").dirs, v(&["/srv"]));
        assert_eq!(reach("cd a && cd b && rm victim").dirs, v(&["a", "b", "a/b"]));
    }

    #[test]
    fn each_overwrite_form_names_the_old_file() {
        for (text, replaces) in [
            ("echo hi > notes.md", &["notes.md"][..]),
            ("cargo test 2>&1 >> /srv/log/run.txt", &["/srv/log/run.txt"]),
            ("make &> build.log", &["build.log"]),
            ("printf x | tee -a one.txt two.txt", &["one.txt", "two.txt"]),
            ("sed -i 's/a/b/' config.toml", &["s/a/b/", "config.toml"]),
            ("sed -i.bak -e 's/a/b/' a.txt b.txt", &["a.txt", "b.txt"]),
            ("perl -pi -e 's/a/b/' main.c", &["main.c"]),
            ("echo x > /dev/null; ls 2>/dev/null", &[]),
        ] {
            assert_eq!(reach(text).replaces, v(replaces), "{text}");
        }
        assert_eq!(reach("cp -r src/a.txt src/b.txt out/").copies, vec![(v(&["src/a.txt", "src/b.txt"]), "out/".to_owned())]);
        assert_eq!(reach("install -m 0755 -t /usr/local/bin tool").copies, vec![(v(&["tool"]), "/usr/local/bin".to_owned())]);
        assert_eq!(reach("mv draft.md final.md").copies, vec![(v(&["draft.md"]), "final.md".to_owned())]);
        assert!(reach("install -d /srv/x").copies.is_empty());
    }

    #[test]
    fn git_forms_and_unnamed_targets() {
        assert_eq!(reach("git clean -fdx").cleans, vec![(None, v(&["-fdx"]))]);
        assert_eq!(reach("git -C /srv/repo clean -f -d build").cleans, vec![(Some("/srv/repo".into()), v(&["-f", "-d", "build"]))]);
        assert!(reach("git clean -n").cleans.is_empty());
        assert_eq!(reach("git reset --hard origin/main").resets, vec![(None, v(&["--hard", "origin/main"]))]);
        assert_eq!(reach("git -C ../app checkout -- src/").resets, vec![(Some("../app".into()), v(&["--", "src/"]))]);
        assert!(reach("git checkout -b topic").resets.is_empty() && reach("git reset --soft HEAD~1").resets.is_empty());
        assert_eq!(reach("cd && rm -r x").dirs, v(&["~"]));
        for text in ["rm -rf ~other/x", "cd - && rm -r x", "pushd /a && popd && rm -r x", "rm -rf \"$BUILD\"", "rm -rf $(cat list)", "cat list | xargs rm", "echo x > \"$OUT\"", "rm -rf {a,b}", "cp a \"$DEST\""] {
            assert!(reach(text).unnamed, "{text}");
        }
        for text in ["ls -la", "cargo build", "git status", "grep -r rm src"] {
            assert!(reach(text).is_empty(), "{text}");
        }
    }
}
