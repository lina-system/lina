//! The home of this invocation, resolved before Python loads.
//!
//! Python picks the home in four places: `hermes_bootstrap` drops a foreign `HERMES_HOME`, the
//! launcher pins an unset one to the root, `_apply_profile_override` in `hermes_cli/main.py`
//! applies the profile, and the `.env` files it loads next can move the home again. The entry
//! ports the plain cases. Every other case is undecided, because a wrong home is a profile leak
//! and an undecided one is only a handoff.

use std::fs;
use std::io::ErrorKind;
use std::path::{Component, Path, PathBuf};

use crate::argv::{self, ProfileFlag, TopLevelFlags};
use crate::dotenv::{self, Sources};
use crate::env::Env;
use crate::{python_space, read_regular};

/// Variables under which Python skips the sticky profile, because a supervisor gave the process
/// its home.
const SUPERVISOR_MARKERS: &[&str] = &[
    "HERMES_SUPERVISED_CHILD",
    "HERMES_S6_SUPERVISED_CHILD",
    "HERMES_GATEWAY_EXTERNAL_SUPERVISOR",
    "HERMES_GATEWAY_PROFILE_PIN",
];

/// Files that make a directory under `profiles/` a profile (`named_profile_has_identity`).
const IDENTITY_MARKERS: &[&str] = &[
    "config.yaml",
    ".env",
    "SOUL.md",
    "profile.yaml",
    "auth.json",
    "state.db",
];

/// Names that move the home once a `.env` layer sets them: `HERMES_HOME` replaces it, and while the
/// process has no `HERMES_HOME` the next three move the root. `HERMES_MANAGED_DIR` points at
/// another managed `.env`, which can set any of them.
const MOVES_HOME: &[&str] = &[
    "HERMES_HOME",
    "LINA_HOME",
    "HERMES_DATA_DIR_SUFFIX",
    "HOME",
    "HERMES_MANAGED_DIR",
];

pub(crate) struct Undecided;

/// The home Python would use, or `None` when the entry cannot tell with certainty.
pub fn resolve(
    args: &[String],
    env: &Env,
    flags: &TopLevelFlags,
    sources: &Sources,
) -> Option<PathBuf> {
    if follows_other_rules(args, env) {
        return None;
    }
    let home = home(args, env, flags).ok()?;
    (!dotenv::may_set(&home, env, sources, MOVES_HOME)).then_some(home)
}

/// Python reads these processes' homes by rules the entry does not port: the invoking user's
/// profiles under `sudo`, a supervisor's fixed slot, the desktop's remote backend, and the slot s6
/// starts for `gateway run`.
fn follows_other_rules(args: &[String], env: &Env) -> bool {
    let mut words = args.iter().filter(|arg| !arg.starts_with('-'));
    let gateway = words.next().is_some_and(|word| word == "gateway");
    env.get("SUDO_USER").is_some()
        || SUPERVISOR_MARKERS
            .iter()
            .any(|name| env.get(name).is_some())
        || (gateway && env.get("INVOCATION_ID").is_some())
        || (gateway && words.next().is_some_and(|word| word == "run"))
        || args.iter().any(|arg| arg == "--ssh-session-token-file")
}

fn home(args: &[String], env: &Env, flags: &TopLevelFlags) -> Result<PathBuf, Undecided> {
    let root = root(env)?;
    let hermes_home = match var(env, "HERMES_HOME")? {
        Some(value) => kept(plain(value)?, &root)?,
        // The launcher pins an unset HERMES_HOME to the root. Python started another way does
        // not, and the two differ when the root itself looks like a profile.
        None if root_of_profile(&root).is_some() => return Err(Undecided),
        None => root.clone(),
    };
    let name = match argv::profile_flag(args, flags) {
        ProfileFlag::Undecided => return Err(Undecided),
        ProfileFlag::Named(name) => name,
        ProfileFlag::Absent if root_of_profile(&hermes_home).is_some() => return Ok(hermes_home),
        ProfileFlag::Absent => match sticky_profile(&root)? {
            Some(name) => name,
            None => return Ok(hermes_home),
        },
    };
    // `resolve_profile_env` anchors profiles at HERMES_HOME, not at the root.
    let base = root_of_profile(&hermes_home).unwrap_or(&hermes_home);
    if name == "default" {
        return Ok(base.to_owned());
    }
    let profile = base.join("profiles").join(&name);
    if is_live(&profile, &name) {
        Ok(profile)
    } else {
        Err(Undecided)
    }
}

/// The root Python falls back to: `LINA_HOME`, otherwise `~/.lina` with the data directory suffix
/// (`hermes_constants.py` `_platform_default_hermes_home`).
pub(crate) fn root(env: &Env) -> Result<PathBuf, Undecided> {
    let user_home = plain(var(env, "HOME")?.ok_or(Undecided)?)?;
    if let Some(lina_home) = var(env, "LINA_HOME")? {
        return plain(lina_home);
    }
    let suffix = var(env, "HERMES_DATA_DIR_SUFFIX")?.unwrap_or_default();
    plain(
        user_home
            .join(format!(".lina{suffix}"))
            .to_str()
            .ok_or(Undecided)?,
    )
}

/// A variable as Python reads it, where empty counts as unset.
fn var<'e>(env: &'e Env, name: &str) -> Result<Option<&'e str>, Undecided> {
    let value = env.text(name).map_err(|_| Undecided)?;
    Ok(value.filter(|value| !value.is_empty()))
}

/// `value` as Python spells it, when Python takes it literally: absolute, with nothing it strips
/// or expands, and nothing its path type spells another way or resolves against the disk.
fn plain(value: &str) -> Result<PathBuf, Undecided> {
    let path = Path::new(value);
    let literal = value.starts_with('/')
        && !value.starts_with("//")
        && !value.contains('$')
        && !value.ends_with(python_space)
        && !path.components().any(|part| part == Component::ParentDir);
    if literal {
        Ok(path.components().collect())
    } else {
        Err(Undecided)
    }
}

/// `home` when Python keeps it as HERMES_HOME. Python resolves symlinks to see whether it lies
/// under the root. Without a symlink below the root the lexical answer is the same. A home
/// outside the root is kept or dropped by the account's home in the password database, which the
/// entry does not read.
fn kept(home: PathBuf, root: &Path) -> Result<PathBuf, Undecided> {
    let below = home.strip_prefix(root).map_err(|_| Undecided)?;
    let mut path = root.to_owned();
    for part in below.components() {
        path.push(part);
        match fs::symlink_metadata(&path) {
            Ok(meta) if meta.file_type().is_symlink() => return Err(Undecided),
            Ok(_) => {}
            Err(error) if error.kind() == ErrorKind::NotFound => break,
            Err(_) => return Err(Undecided),
        }
    }
    Ok(home)
}

/// `<root>` of a home shaped `<root>/profiles/<name>`.
pub(crate) fn root_of_profile(home: &Path) -> Option<&Path> {
    let profiles = home.parent()?;
    if profiles.file_name()? == "profiles" {
        profiles.parent()
    } else {
        None
    }
}

/// The name in `<root>/active_profile`, or `None` when the file names no profile.
fn sticky_profile(root: &Path) -> Result<Option<String>, Undecided> {
    let bytes = match read_regular(&root.join("active_profile")) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(None),
        Err(_) => return Err(Undecided),
    };
    let text = bytes.strip_prefix("\u{feff}".as_bytes()).unwrap_or(&bytes);
    let text = std::str::from_utf8(text).map_err(|_| Undecided)?;
    if text.trim().is_empty() {
        return Ok(None);
    }
    argv::profile_name(text).map(Some).ok_or(Undecided)
}

/// `named_profile_is_live`, true only when the entry is certain of it.
fn is_live(profile: &Path, name: &str) -> bool {
    let tombstone = profile.with_file_name(".deleted").join(name);
    fs::metadata(profile).is_ok_and(|meta| meta.is_dir())
        && IDENTITY_MARKERS.iter().any(|marker| {
            fs::symlink_metadata(profile.join(marker))
                .is_ok_and(|meta| meta.is_file() || meta.file_type().is_symlink())
        })
        && fs::metadata(tombstone).is_err_and(|error| error.kind() == ErrorKind::NotFound)
}

#[cfg(test)]
mod tests {
    use std::ffi::OsString;
    use std::os::unix::ffi::OsStringExt;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use super::*;

    /// A directory that stands in for the user's home in one case.
    struct Scratch(PathBuf);

    impl Scratch {
        fn new() -> Self {
            static NEXT: AtomicUsize = AtomicUsize::new(0);
            let name = format!(
                "lina-cli-home-{}-{}",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            );
            let path: PathBuf = std::env::temp_dir().join(name).components().collect();
            fs::create_dir_all(&path).unwrap();
            Self(path)
        }

        fn text(&self) -> &str {
            self.0.to_str().unwrap()
        }

        fn write(&self, relative: &str, contents: &[u8]) {
            let path = self.0.join(relative);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, contents).unwrap();
        }

        fn resolve(&self, vars: &[(&str, OsString)], args: &[&str]) -> Option<String> {
            let mut env = vec![(OsString::from("HOME"), OsString::from(self.text()))];
            env.extend(
                vars.iter()
                    .map(|(name, value)| (OsString::from(name), value.clone())),
            );
            let args: Vec<String> = args.iter().map(|arg| (*arg).to_owned()).collect();
            let flags = TopLevelFlags {
                required: ["-m".to_owned()].into(),
                optional: Default::default(),
                switches: Default::default(),
            };
            resolve(&args, &env.into_iter().collect(), &flags, &self.sources())
                .map(|home| home.into_os_string().into_string().unwrap())
        }

        fn sources(&self) -> Sources {
            Sources {
                checkout: self.0.join("checkout"),
                managed: Some(self.0.join("managed")),
            }
        }
    }

    impl Drop for Scratch {
        fn drop(&mut self) {
            fs::remove_dir_all(&self.0).unwrap();
        }
    }

    /// One row of the home table: files to lay out, variables and arguments, all with `{s}` for
    /// the scratch home, and the home Python ends with, or `None` for a handoff.
    type Row = (
        &'static str,
        &'static [(&'static str, &'static [u8])],
        &'static [(&'static str, &'static str)],
        &'static [&'static str],
        Option<&'static str>,
    );

    const LIVE_WORK: (&str, &[u8]) = (".lina/profiles/work/config.yaml", b"");
    const STICKY_WORK: (&str, &[u8]) = (".lina/active_profile", b"work\n");
    const CONFIG_PATH: &[&str] = &["config", "path"];
    const P_WORK: &[&str] = &["-p", "work", "config", "path"];

    const DECIDED: &[Row] = &[
        (
            "no profile anywhere",
            &[],
            &[],
            CONFIG_PATH,
            Some("{s}/.lina"),
        ),
        (
            "sticky default",
            &[(".lina/active_profile", b"default\n")],
            &[],
            CONFIG_PATH,
            Some("{s}/.lina"),
        ),
        (
            "blank sticky file",
            &[(".lina/active_profile", b" \n")],
            &[],
            CONFIG_PATH,
            Some("{s}/.lina"),
        ),
        (
            "sticky profile",
            &[STICKY_WORK, LIVE_WORK],
            &[],
            CONFIG_PATH,
            Some("{s}/.lina/profiles/work"),
        ),
        (
            "sticky name with a byte order mark and capitals",
            &[
                (".lina/active_profile", b"\xef\xbb\xbfWork\r\n"),
                (".lina/profiles/work/SOUL.md", b""),
            ],
            &[],
            CONFIG_PATH,
            Some("{s}/.lina/profiles/work"),
        ),
        (
            "flag profile",
            &[LIVE_WORK],
            &[],
            P_WORK,
            Some("{s}/.lina/profiles/work"),
        ),
        (
            "flag profile after the command",
            &[LIVE_WORK],
            &[],
            &["config", "path", "--profile", "Work"],
            Some("{s}/.lina/profiles/work"),
        ),
        (
            "flag wins over a sticky profile",
            &[(".lina/active_profile", b"gone\n"), LIVE_WORK],
            &[],
            P_WORK,
            Some("{s}/.lina/profiles/work"),
        ),
        (
            "flag default",
            &[STICKY_WORK, LIVE_WORK],
            &[],
            &["-p", "default", "config", "path"],
            Some("{s}/.lina"),
        ),
        (
            "inline flag default",
            &[STICKY_WORK, LIVE_WORK],
            &[],
            &["--profile=Default", "config", "path"],
            Some("{s}/.lina"),
        ),
        (
            "HERMES_HOME of a profile, which Python does not check",
            &[STICKY_WORK, LIVE_WORK],
            &[("HERMES_HOME", "{s}/.lina/profiles/other")],
            CONFIG_PATH,
            Some("{s}/.lina/profiles/other"),
        ),
        (
            "HERMES_HOME at the root reads the sticky file",
            &[STICKY_WORK, LIVE_WORK],
            &[("HERMES_HOME", "{s}/.lina")],
            CONFIG_PATH,
            Some("{s}/.lina/profiles/work"),
        ),
        (
            "HERMES_HOME below the root that is not a profile",
            &[],
            &[("HERMES_HOME", "{s}/.lina/sub")],
            CONFIG_PATH,
            Some("{s}/.lina/sub"),
        ),
        (
            "flag profile under HERMES_HOME anchors at it",
            &[(".lina/sub/profiles/work/.env", b"")],
            &[("HERMES_HOME", "{s}/.lina/sub")],
            P_WORK,
            Some("{s}/.lina/sub/profiles/work"),
        ),
        (
            "flag profile under a profile HERMES_HOME anchors at its root",
            &[LIVE_WORK],
            &[("HERMES_HOME", "{s}/.lina/profiles/other")],
            P_WORK,
            Some("{s}/.lina/profiles/work"),
        ),
        (
            "flag default under a profile HERMES_HOME",
            &[],
            &[("HERMES_HOME", "{s}/.lina/profiles/other")],
            &["-p", "default", "config", "path"],
            Some("{s}/.lina"),
        ),
        (
            "LINA_HOME is the root",
            &[
                ("data/active_profile", b"work"),
                ("data/profiles/work/state.db", b""),
            ],
            &[("LINA_HOME", "{s}/data"), ("HERMES_HOME", "{s}/data")],
            CONFIG_PATH,
            Some("{s}/data/profiles/work"),
        ),
        (
            "data directory suffix",
            &[],
            &[("HERMES_DATA_DIR_SUFFIX", "-dev")],
            CONFIG_PATH,
            Some("{s}/.lina-dev"),
        ),
        (
            "Python's spelling of a path",
            &[],
            &[
                ("HOME", "{s}//./"),
                ("HERMES_HOME", "{s}/.lina//profiles/./other/"),
            ],
            CONFIG_PATH,
            Some("{s}/.lina/profiles/other"),
        ),
        (
            "INVOCATION_ID outside a gateway command",
            &[],
            &[("INVOCATION_ID", "1")],
            CONFIG_PATH,
            Some("{s}/.lina"),
        ),
    ];

    const UNDECIDED: &[Row] = &[
        (
            "HERMES_HOME outside the root",
            &[],
            &[("HERMES_HOME", "{s}/elsewhere")],
            CONFIG_PATH,
            None,
        ),
        (
            "HERMES_HOME outside LINA_HOME",
            &[],
            &[("LINA_HOME", "{s}/data"), ("HERMES_HOME", "{s}/.lina")],
            CONFIG_PATH,
            None,
        ),
        ("missing profile", &[], &[], P_WORK, None),
        (
            "profile without identity",
            &[(".lina/profiles/work/notes.txt", b"")],
            &[],
            P_WORK,
            None,
        ),
        (
            "deleted profile",
            &[LIVE_WORK, (".lina/profiles/.deleted/work", b"deleted\n")],
            &[],
            P_WORK,
            None,
        ),
        (
            "reserved profile",
            &[(".lina/profiles/hermes/config.yaml", b"")],
            &[],
            &["-p", "hermes", "config", "path"],
            None,
        ),
        (
            "invalid profile",
            &[],
            &[],
            &["-p", "Bad Name", "config", "path"],
            None,
        ),
        (
            "missing sticky profile",
            &[STICKY_WORK],
            &[],
            CONFIG_PATH,
            None,
        ),
        (
            "invalid sticky profile",
            &[(".lina/active_profile", b"Bad Name")],
            &[],
            CONFIG_PATH,
            None,
        ),
        (
            "sticky file that is not UTF-8",
            &[(".lina/active_profile", b"w\xffrk")],
            &[],
            CONFIG_PATH,
            None,
        ),
        (
            "sticky file that cannot be read",
            &[(".lina/active_profile/x", b"")],
            &[],
            CONFIG_PATH,
            None,
        ),
        (
            "SUDO_USER",
            &[LIVE_WORK],
            &[("SUDO_USER", "someone")],
            P_WORK,
            None,
        ),
        (
            "supervised child",
            &[],
            &[("HERMES_SUPERVISED_CHILD", "1")],
            CONFIG_PATH,
            None,
        ),
        (
            "s6 supervised child",
            &[],
            &[("HERMES_S6_SUPERVISED_CHILD", "1")],
            CONFIG_PATH,
            None,
        ),
        (
            "external supervisor",
            &[],
            &[("HERMES_GATEWAY_EXTERNAL_SUPERVISOR", "1")],
            CONFIG_PATH,
            None,
        ),
        (
            "gateway profile pin",
            &[],
            &[("HERMES_GATEWAY_PROFILE_PIN", "1")],
            CONFIG_PATH,
            None,
        ),
        (
            "systemd gateway",
            &[],
            &[("INVOCATION_ID", "1")],
            &["gateway", "status"],
            None,
        ),
        ("gateway run", &[], &[], &["gateway", "run"], None),
        (
            "desktop SSH backend",
            &[],
            &[],
            &["serve", "--ssh-session-token-file", "t"],
            None,
        ),
        (
            "root that looks like a profile while HERMES_HOME is unset",
            &[],
            &[("LINA_HOME", "{s}/profiles/x")],
            CONFIG_PATH,
            None,
        ),
        ("relative HOME", &[], &[("HOME", "home")], CONFIG_PATH, None),
        (
            "HOME with a variable",
            &[],
            &[("HOME", "{s}/$USER")],
            CONFIG_PATH,
            None,
        ),
        (
            "HOME with two leading slashes",
            &[],
            &[("HOME", "/{s}")],
            CONFIG_PATH,
            None,
        ),
        (
            "LINA_HOME with a tilde",
            &[],
            &[("LINA_HOME", "~/data")],
            CONFIG_PATH,
            None,
        ),
        (
            "LINA_HOME with trailing space",
            &[],
            &[("LINA_HOME", "{s}/data ")],
            CONFIG_PATH,
            None,
        ),
        (
            "relative HERMES_HOME",
            &[],
            &[("HERMES_HOME", ".lina")],
            CONFIG_PATH,
            None,
        ),
        (
            "HERMES_HOME with a parent step",
            &[],
            &[("HERMES_HOME", "{s}/.lina/../.lina")],
            CONFIG_PATH,
            None,
        ),
        (
            "HERMES_HOME that is only space",
            &[],
            &[("HERMES_HOME", " ")],
            CONFIG_PATH,
            None,
        ),
        (
            "suffix that leaves the home",
            &[],
            &[("HERMES_DATA_DIR_SUFFIX", "/../x")],
            CONFIG_PATH,
            None,
        ),
    ];

    fn check(rows: &[Row]) {
        for (name, files, vars, args, expected) in rows {
            let scratch = Scratch::new();
            for (path, contents) in *files {
                scratch.write(path, contents);
            }
            let fill = |text: &str| text.replace("{s}", scratch.text());
            let vars: Vec<(&str, OsString)> = vars
                .iter()
                .map(|(var, value)| (*var, fill(value).into()))
                .collect();
            assert_eq!(scratch.resolve(&vars, args), expected.map(fill), "{name}");
        }
    }

    #[test]
    fn decided_rows_give_the_home_python_uses() {
        check(DECIDED);
    }

    #[test]
    fn undecided_rows_hand_off() {
        check(UNDECIDED);
    }

    #[test]
    fn a_missing_or_undecodable_variable_hands_off() {
        let scratch = Scratch::new();
        let not_utf8 = || OsString::from_vec(b"/w\xffrk".to_vec());
        let flags = TopLevelFlags {
            required: Default::default(),
            optional: Default::default(),
            switches: Default::default(),
        };
        let unset = resolve(&[], &Env::default(), &flags, &scratch.sources());
        assert_eq!(unset, None, "HOME unset");
        for name in ["HOME", "LINA_HOME", "HERMES_HOME", "HERMES_DATA_DIR_SUFFIX"] {
            assert_eq!(scratch.resolve(&[(name, not_utf8())], &[]), None, "{name}");
        }
    }

    #[test]
    fn a_dotenv_layer_that_moves_the_home_hands_off() {
        // The home's own files, a profile's, the project's and the managed one.
        let layers: [(&str, &[&str]); 5] = [
            (".lina/.env", CONFIG_PATH),
            (".lina/.op.env", CONFIG_PATH),
            (".lina/profiles/work/.env", P_WORK),
            ("checkout/.env", CONFIG_PATH),
            ("managed/.env", CONFIG_PATH),
        ];
        for (layer, args) in layers {
            for name in MOVES_HOME {
                for line in [format!("{name}=/x\n"), format!("export {name}=/x\n")] {
                    let scratch = Scratch::new();
                    scratch.write(LIVE_WORK.0, LIVE_WORK.1);
                    assert!(scratch.resolve(&[], args).is_some(), "{layer}: no line");
                    scratch.write(layer, line.as_bytes());
                    assert_eq!(scratch.resolve(&[], args), None, "{layer}: {line:?}");
                }
            }
        }
    }

    #[test]
    fn a_dotenv_line_that_names_no_home_variable_is_read() {
        for line in [
            "PATH=$HOME/bin:${HOME}/.local/bin\n",
            "JAVA_HOME=/opt/java\n",
            "HOMEPAGE=x\n",
            "OPENAI_API_KEY=sk-x\n",
        ] {
            let scratch = Scratch::new();
            scratch.write(".lina/.env", line.as_bytes());
            let root = format!("{}/.lina", scratch.text());
            assert_eq!(scratch.resolve(&[], CONFIG_PATH), Some(root), "{line:?}");
        }
    }

    #[test]
    fn a_symlink_below_the_root_hands_off() {
        let scratch = Scratch::new();
        scratch.write("elsewhere/config.yaml", b"");
        fs::create_dir_all(scratch.0.join(".lina/profiles")).unwrap();
        std::os::unix::fs::symlink(
            scratch.0.join("elsewhere"),
            scratch.0.join(".lina/profiles/work"),
        )
        .unwrap();
        let home = format!("{}/.lina/profiles/work", scratch.text());
        assert_eq!(scratch.resolve(&[("HERMES_HOME", home.into())], &[]), None);
    }

    #[test]
    fn a_dangling_symlink_marks_a_live_profile() {
        let scratch = Scratch::new();
        fs::create_dir_all(scratch.0.join(".lina/profiles/work")).unwrap();
        std::os::unix::fs::symlink(
            scratch.0.join("gone"),
            scratch.0.join(".lina/profiles/work/auth.json"),
        )
        .unwrap();
        assert_eq!(
            scratch.resolve(&[], P_WORK),
            Some(format!("{}/.lina/profiles/work", scratch.text()))
        );
    }
}
