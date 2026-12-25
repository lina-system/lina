//! Keeps the sign-in of a Git address out of the arguments of git and of the core, which every local user can read. git
//! gets the address without it and asks for it through a credential helper, which reads it from git's environment.

use std::env;
use std::ffi::{OsStr, OsString};
use std::os::unix::ffi::{OsStrExt as _, OsStringExt as _};

use percent_encoding::{NON_ALPHANUMERIC, percent_decode_str, percent_encode};
use tokio::process::Command;

/// The commands that take an address. It is always the first argument after `--`.
const REMOTE: [&str; 4] = ["clone", "fetch", "ls-remote", "push"];
const USER: &str = "LINA_GIT_USER";
const PASSWORD: &str = "LINA_GIT_PASSWORD";
const PROTOCOL: &str = "LINA_GIT_PROTOCOL";
const HOST: &str = "LINA_GIT_HOST";
/// Answers only for the host of the address, so a redirect to another one gets nothing. git's own way to bind a helper to
/// a host refuses names with an underscore. It names no value itself, and `printf` is part of the shell, so the values
/// are in no argument here either.
const HELPER: &str = r#"credential.helper=!f() { test "$1" = get || return 0; while IFS='=' read -r k v; do case "$k" in protocol) p=$v;; host) h=$v;; esac; done; test "$p" = "$LINA_GIT_PROTOCOL" && test "$h" = "$LINA_GIT_HOST" && printf 'username=%s\npassword=%s\n' "$LINA_GIT_USER" "$LINA_GIT_PASSWORD"; }; f"#;

/// A flag with the address of a Git host, and the variable that gives its sign-in.
pub struct Flag {
    name: &'static str,
    pub variable: &'static str,
}

pub const FORGE: Flag = Flag {
    name: "--forge",
    variable: "LINA_FORGE_SIGN_IN",
};
pub const FORGE_SYNC: Flag = Flag {
    name: "--forge-sync",
    variable: "LINA_FORGE_SYNC_SIGN_IN",
};

#[derive(Debug, thiserror::Error)]
pub enum BadSignIn {
    #[error("{1} is <user>:<password>, for an http or https address in {0}")]
    Variable(&'static str, &'static str),
    #[error(
        "the address in {0} holds an @ after its host: leave a password out of it and set {1}=<user>:<password>, and write an @ of the path as %40"
    )]
    Unencoded(&'static str, &'static str),
    #[error(
        "the address in {0} holds a user name without a password, which may be a token: leave it out and set {1}=<user>:<password>"
    )]
    NameAlone(&'static str, &'static str),
}

impl Flag {
    /// The address of this flag with the sign-in of its variable, which takes the place of one in the address. A folder of
    /// this machine takes none, so a check of a local copy may run with the variable set.
    pub fn address(&self, given: &str) -> Result<String, BadSignIn> {
        if unencoded(given) {
            return Err(BadSignIn::Unencoded(self.name, self.variable));
        }
        if name_alone(given) {
            return Err(BadSignIn::NameAlone(self.name, self.variable));
        }
        if let Some(p) = parts(given) {
            let instead = if web(p.scheme) {
                format!("set {}=<user>:<password>", self.variable)
            } else {
                "sign in with a key".to_owned()
            };
            eprintln!(
                "lina-core: the password in {} is in the arguments of this command, which every local user can read: leave it out there and {instead}",
                self.name
            );
        }
        match env::var_os(self.variable) {
            Some(sign_in) if !sign_in.is_empty() && !local(given) => {
                with(given, &sign_in).ok_or(BadSignIn::Variable(self.name, self.variable))
            }
            _ => Ok(given.to_owned()),
        }
    }
}

/// Whether git reads `address` as a folder of this machine.
fn local(address: &str) -> bool {
    match address.split_once("://") {
        Some((scheme, _)) => scheme == "file",
        // `<host>:<path>` is ssh.
        None => !address.split('/').next().is_some_and(|s| s.contains(':')),
    }
}

/// Whether a web address holds a user name and no password.
fn name_alone(address: &str) -> bool {
    address
        .split_once("://")
        .filter(|(scheme, _)| web(scheme))
        .and_then(|(_, rest)| rest.split(['/', '?', '#']).next())
        .is_some_and(|host| host.contains('@') && parts(address).is_none())
}

/// An address in parts: `<scheme>://<user>:<password>@<rest>`, both still encoded.
struct Parts<'a> {
    scheme: &'a str,
    user: &'a str,
    password: &'a str,
    rest: &'a str,
}

/// `None` for an address without a password. A user name alone signs nobody in.
fn parts(address: &str) -> Option<Parts<'_>> {
    let (scheme, rest) = address.split_once("://")?;
    let host = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    let at = rest[..host].rfind('@')?;
    let (user, password) = rest[..at].split_once(':')?;
    Some(Parts {
        scheme,
        user,
        password,
        rest: &rest[at + 1..],
    })
}

fn web(scheme: &str) -> bool {
    matches!(scheme, "http" | "https" | "ftp" | "ftps")
}

/// Whether a password of `address` may hold a `/`, `?` or `#` as it is. It then ends the host there, and nobody can tell
/// the password from the path, so every `@` after the host counts.
fn unencoded(address: &str) -> bool {
    address
        .split_once("://")
        .filter(|(scheme, _)| web(scheme))
        .and_then(|(_, rest)| rest.split_once(['/', '?', '#']))
        .is_some_and(|(_, after)| after.contains('@'))
}

/// `address` without its password. Over ssh the user name stays, because it is part of where to go.
pub(crate) fn bare(address: &str) -> String {
    match parts(address) {
        Some(p) if web(p.scheme) => format!("{}://{}", p.scheme, p.rest),
        Some(p) => format!("{}://{}@{}", p.scheme, p.user, p.rest),
        None => address.to_owned(),
    }
}

/// `address` with this sign-in, `<user>:<password>` as they are, in place of its own. `None` when `sign_in` has no
/// password or `address` is not of a kind that takes one.
fn with(address: &str, sign_in: &OsStr) -> Option<String> {
    let sign_in = sign_in.as_bytes();
    let colon = sign_in.iter().position(|b| *b == b':')?;
    let (scheme, rest) = address.split_once("://").filter(|(s, _)| web(s))?;
    let host = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    let rest = &rest[rest[..host].rfind('@').map_or(0, |at| at + 1)..];
    let encoded = |bytes| percent_encode(bytes, NON_ALPHANUMERIC);
    Some(format!(
        "{scheme}://{}:{}@{rest}",
        encoded(&sign_in[..colon]),
        encoded(&sign_in[colon + 1..])
    ))
}

fn decoded(text: &str) -> OsString {
    OsString::from_vec(percent_decode_str(text).collect())
}

/// The sign-in of `address` as a variable of [`Flag`] holds it.
pub(crate) fn of(address: &str) -> Option<OsString> {
    let p = parts(address).filter(|p| web(p.scheme))?;
    let mut sign_in = decoded(p.user);
    sign_in.push(":");
    sign_in.push(decoded(p.password));
    Some(sign_in)
}

/// Gives `args` to `git`, with the address of a remote command as [`bare`] names it and its sign-in in the environment.
pub fn arguments(git: &mut Command, args: &[&str]) {
    let remote = REMOTE.contains(&args[0]);
    let at = args.iter().position(|arg| *arg == "--").map(|at| at + 1);
    let Some(at) = at.filter(|at| remote && args.get(*at).is_some_and(|a| parts(a).is_some()))
    else {
        git.args(args);
        return;
    };
    if let Some(p) = parts(args[at]).filter(|p| web(p.scheme)) {
        let host = p.rest.split(['/', '?', '#']).next().unwrap_or_default();
        // The empty value sets aside the machine's own helpers, which would otherwise be asked first and be told to keep
        // the sign-in.
        git.args(["-c", "credential.helper=", "-c", HELPER]);
        git.env(PROTOCOL, p.scheme)
            .env(HOST, host)
            .env(USER, decoded(p.user))
            .env(PASSWORD, decoded(p.password));
    }
    git.args(&args[..at])
        .arg(bare(args[at]))
        .args(&args[at + 1..]);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn git_gets_an_address_without_its_password_and_everything_else_as_it_was() {
        let given = |args: &[&str]| {
            let mut git = Command::new("git");
            arguments(&mut git, args);
            let args = git.as_std().get_args();
            args.map(|a| a.to_string_lossy().into_owned())
                .collect::<Vec<_>>()
        };
        let secret = "https://someone:synthetic@git.example.com:8443/a.git";
        let push = given(&["push", "--quiet", "--", secret, "a:b"]);
        assert!(!push.iter().any(|arg| arg.contains("synthetic")));
        assert_eq!(
            push[push.len() - 5..],
            [
                "push",
                "--quiet",
                "--",
                "https://git.example.com:8443/a.git",
                "a:b"
            ]
        );
        let over_ssh = given(&["fetch", "--", "ssh://git:synthetic@git.example.com/a.git"]);
        assert_eq!(over_ssh, ["fetch", "--", "ssh://git@git.example.com/a.git"]);
        for same in [
            &["push", "--", "git@github.com:example/a.git", "a:b"][..],
            &["push", "--", "ssh://git@git.example.com/a.git"],
            &["push", "--", "https://someone@git.example.com/a.git"],
            &["ls-remote", "--", "https://git.example.com/a:b@c.git"],
            &["clone", "--", "/srv/outside/a.git", "repo"],
            // Text that is not an address of this command.
            &["commit-tree", "tree", "-m", secret],
            &["log", "--", secret],
        ] {
            assert_eq!(given(same), same);
        }
    }

    #[test]
    fn an_address_whose_password_could_be_taken_for_its_path_is_refused() {
        for odd in [
            "someone:pa/ss@git.example.com",
            "someone:pa?ss@git.example.com",
            "someone:pa#ss@git.example.com",
            "someone:/pass@git.example.com",
            "someone:12/ss@git.example.com",
            "someone:p@x/ss@git.example.com",
            "someone:p]x/ss@git.example.com",
            "some/one:pass@git.example.com",
            // A token can stand there without a password.
            "token@git.example.com",
            "someone%3Apass@git.example.com",
        ] {
            let address = format!("https://{odd}/{{repo}}.git");
            let said = FORGE.address(&address).unwrap_err().to_string();
            assert!(
                said.contains(FORGE.variable) && !said.contains("git.example.com"),
                "{said}"
            );
        }
        for plain in [
            "https://git.example.com:8443/a%40b/{repo}.git",
            "http://[::1]:8080/{repo}.git",
            "https://someone:pa%2Fss@git.example.com/{repo}.git",
            "git@github.com:example/{repo}.git",
            "ssh://git@git.example.com/a@b/{repo}.git",
            "file:///srv/a:b/c@d/{repo}.git",
            "/srv/c@d/{repo}.git",
        ] {
            assert!(!unencoded(plain) && !name_alone(plain), "{plain}");
        }
    }

    #[test]
    fn a_folder_of_this_machine_is_told_from_a_host() {
        for here in [
            "file:///srv/{repo}.git",
            "/srv/a:b/{repo}.git",
            "repos/{repo}.git",
        ] {
            assert!(local(here), "{here}");
        }
        for there in [
            "https://git.example.com/{repo}.git",
            "ssh://git.example.com/{repo}.git",
            "git@github.com:example/{repo}.git",
        ] {
            assert!(!local(there), "{there}");
        }
    }

    #[test]
    fn a_sign_in_given_apart_takes_the_place_of_the_one_in_the_address() {
        let there = "https://git.example.com/{repo}.git";
        let whole = with(there, OsStr::new("some one:a:b@/%")).unwrap();
        assert_eq!(bare(&whole), there);
        assert_eq!(of(&whole).unwrap(), "some one:a:b@/%");
        let old = "https://old:gone@git.example.com/{repo}.git";
        assert_eq!(with(old, OsStr::new("some one:a:b@/%")), Some(whole));
        let not_text = OsStr::from_bytes(b"someone:caf\xe9");
        assert_eq!(of(&with(there, not_text).unwrap()).unwrap(), not_text);
        for (address, sign_in) in [
            (there, "token-alone"),
            ("ssh://git.example.com/{repo}.git", "a:b"),
            ("git@github.com:example/{repo}.git", "a:b"),
            ("/srv/{repo}.git", "a:b"),
        ] {
            assert_eq!(with(address, OsStr::new(sign_in)), None, "{address}");
        }
    }
}
