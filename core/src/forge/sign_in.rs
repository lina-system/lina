//! Keeps the sign-in of a Git address out of git's arguments, which every local user can read. git gets the address
//! without it and asks for it through a credential helper, which reads it from git's environment.

use std::ffi::OsString;
use std::os::unix::ffi::OsStringExt as _;

use percent_encoding::{NON_ALPHANUMERIC, percent_decode_str, utf8_percent_encode};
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

/// Whether git's own arguments would show a password for `address`.
pub(super) fn shown(address: &str) -> bool {
    parts(address).is_some()
}

/// Whether `address` reads like one whose password holds a `/`, `?` or `#` as it is. It then ends the host there, so nobody
/// can tell the password from the path.
pub(super) fn unencoded(address: &str) -> bool {
    let Some((_, rest)) = address.split_once("://").filter(|(s, _)| web(s)) else {
        return false;
    };
    let host = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    let (host, after) = rest.split_at(host);
    let port = host.rsplit(']').next().and_then(|h| h.split_once(':'));
    let odd = |(_, port): (&str, &str)| !port.bytes().all(|b| b.is_ascii_digit());
    !host.contains('@') && after.contains('@') && port.is_some_and(odd)
}

/// `address` without its password. Over ssh the user name stays, because it is part of where to go.
pub(super) fn bare(address: &str) -> String {
    match parts(address) {
        Some(p) if web(p.scheme) => format!("{}://{}", p.scheme, p.rest),
        Some(p) => format!("{}://{}@{}", p.scheme, p.user, p.rest),
        None => address.to_owned(),
    }
}

/// `address` with this sign-in, `<user>:<password>` as they are, in place of its own. `None` when `sign_in` has no
/// password or `address` is not of a kind that takes one.
pub(super) fn with(address: &str, sign_in: &str) -> Option<String> {
    let (user, password) = sign_in.split_once(':')?;
    let (scheme, rest) = address.split_once("://").filter(|(s, _)| web(s))?;
    let host = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    let rest = &rest[rest[..host].rfind('@').map_or(0, |at| at + 1)..];
    let encoded = |text| utf8_percent_encode(text, NON_ALPHANUMERIC);
    Some(format!(
        "{scheme}://{}:{}@{rest}",
        encoded(user),
        encoded(password)
    ))
}

/// Gives `args` to `git`, with the address of a remote command as [`bare`] names it and its sign-in in the environment.
pub(super) fn arguments(git: &mut Command, args: &[&str]) {
    let remote = REMOTE.contains(&args[0]);
    let at = args.iter().position(|arg| *arg == "--").map(|at| at + 1);
    let Some(at) = at.filter(|at| remote && args.get(*at).is_some_and(|a| shown(a))) else {
        git.args(args);
        return;
    };
    if let Some(p) = parts(args[at]).filter(|p| web(p.scheme)) {
        let host = p.rest.split(['/', '?', '#']).next().unwrap_or_default();
        // The empty value sets aside the machine's own helpers, which would otherwise be asked first and be told to keep
        // the sign-in.
        git.args(["-c", "credential.helper=", "-c", HELPER]);
        let decoded = |text| OsString::from_vec(percent_decode_str(text).collect());
        git.env(PROTOCOL, p.scheme)
            .env(HOST, decoded(host))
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
    fn a_password_that_ends_the_host_is_told_from_a_port_and_a_path() {
        for odd in ["pa/ss", "pa?ss", "pa#ss"] {
            let address = format!("https://someone:{odd}@git.example.com/{{repo}}.git");
            assert!(unencoded(&address), "{address}");
        }
        for plain in [
            "https://git.example.com:8443/a@b/{repo}.git",
            "https://git.example.com/a:b@c/{repo}.git",
            "http://[::1]:8080/a@b/{repo}.git",
            "http://[::1]/a@b/{repo}.git",
            "https://someone:pa%2Fss@git.example.com/a@b/{repo}.git",
            "git@github.com:example/{repo}.git",
            "file:///srv/a:b/c@d/{repo}.git",
        ] {
            assert!(!unencoded(plain), "{plain}");
        }
    }

    #[test]
    fn a_sign_in_given_apart_takes_the_place_of_the_one_in_the_address() {
        let there = "https://git.example.com/{repo}.git";
        let whole = with(there, "some one:a:b@/%").unwrap();
        assert_eq!(bare(&whole), there);
        let p = parts(&whole).unwrap();
        let decoded = |text| percent_decode_str(text).decode_utf8().unwrap();
        assert_eq!(decoded(p.user), "some one");
        assert_eq!(decoded(p.password), "a:b@/%");
        let old = "https://old:gone@git.example.com/{repo}.git";
        assert_eq!(with(old, "some one:a:b@/%"), Some(whole));
        for (address, sign_in) in [
            (there, "token-alone"),
            ("ssh://git.example.com/{repo}.git", "a:b"),
            ("git@github.com:example/{repo}.git", "a:b"),
            ("/srv/{repo}.git", "a:b"),
        ] {
            assert_eq!(with(address, sign_in), None, "{address}");
        }
    }
}
