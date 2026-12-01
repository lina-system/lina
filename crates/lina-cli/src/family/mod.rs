//! The family registry and the decision between a native run and the handoff.

use std::ffi::OsString;
use std::path::PathBuf;

use crate::argv::{self, Command, TopLevelFlags};
use crate::dotenv::Sources;
use crate::env::Env;
use crate::install::{self, Install};
use crate::selector::{self, Selector};
use crate::{Cause, Impl, home};

/// What a native command receives from the decision.
#[derive(Debug)]
pub struct Context {
    pub home: PathBuf,
}

/// One command family. A port adds its module and one line in `REGISTRY`.
#[derive(Debug)]
pub struct Family {
    pub key: &'static str,
    /// What the family runs on when `cli.rust_families` does not name it.
    pub default: Impl,
    /// The first positional tokens this family owns.
    pub commands: &'static [&'static str],
    /// The verbs the family still hands to Python.
    pub refusal: fn(&[String]) -> Option<Cause>,
    /// Runs the command and returns its exit status.
    pub run: fn(&Context, &[String]) -> u8,
}

pub const REGISTRY: &[Family] = &[];

#[derive(Clone, Copy, Debug)]
pub enum Route<'r> {
    Python,
    Rust(&'r Family),
}

#[derive(Debug)]
pub struct Decision<'r> {
    pub route: Route<'r>,
    pub family: Option<&'r str>,
    pub cause: Cause,
    pub home: Option<PathBuf>,
}

/// Everything the decision reads besides files.
#[derive(Debug)]
pub struct Invocation<'a> {
    pub args: &'a [OsString],
    pub env: &'a Env,
    pub install: &'a Install,
    pub build_sha: &'a str,
}

/// Decides once, in the order of the design: launcher switches, family, home, install state,
/// selector, gate. Every step that is not certain ends in the handoff.
pub fn decide<'r>(invocation: &Invocation, registry: &'r [Family]) -> Decision<'r> {
    let python = |cause, family, home| Decision {
        route: Route::Python,
        family,
        cause,
        home,
    };
    if argv::launcher_switch(invocation.args).is_some() {
        return python(Cause::LauncherSwitch, None, None);
    }
    let Some(args) = utf8(invocation.args) else {
        return python(Cause::HomeUndecided, None, None);
    };
    let flags = TopLevelFlags::embedded();
    let family = match argv::command(&args, &flags) {
        Command::Token(token) => registry
            .iter()
            .find(|family| family.commands.contains(&token)),
        Command::Bare | Command::Uncertain => None,
    };
    let key = family.map(|family| family.key);
    // The `.env` files that can move the home lie in the checkout and the managed scope.
    let Some(sources) = Sources::of(invocation.install.root.as_deref(), invocation.env) else {
        return python(Cause::HomeUndecided, key, None);
    };
    let Some(home) = home::resolve(&args, invocation.env, &flags, &sources) else {
        return python(Cause::HomeUndecided, key, None);
    };
    if let Some(cause) = install::check(
        invocation.install,
        &home,
        invocation.env,
        invocation.build_sha,
    ) {
        return python(cause, key, Some(home));
    }
    let Ok(Selector { cli_impl, families }) = selector::read(&home, invocation.env, &sources)
    else {
        return python(Cause::ConfigUnreadable, key, Some(home));
    };
    match cli_impl {
        None => return python(Cause::Default, key, Some(home)),
        Some(Impl::Python) => return python(Cause::Selector, key, Some(home)),
        Some(Impl::Rust) => {}
    }
    let Some(family) = family else {
        return python(Cause::Unported, None, Some(home));
    };
    match families.get(family.key) {
        Some(Impl::Python) => return python(Cause::Selector, key, Some(home)),
        None if family.default == Impl::Python => {
            return python(Cause::Default, key, Some(home));
        }
        Some(Impl::Rust) | None => {}
    }
    if let Some(cause) = (family.refusal)(&args) {
        return python(cause, key, Some(home));
    }
    Decision {
        route: Route::Rust(family),
        family: key,
        cause: Cause::Selector,
        home: Some(home),
    }
}

fn utf8(args: &[OsString]) -> Option<Vec<String>> {
    args.iter()
        .map(|arg| arg.to_str().map(str::to_owned))
        .collect()
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::os::unix::ffi::OsStringExt;
    use std::path::Path;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use super::*;

    const BUILD: &str = "0123456789abcdef0123456789abcdef01234567";

    fn refuse_the_verb_refused(args: &[String]) -> Option<Cause> {
        args.iter()
            .any(|arg| arg == "refused")
            .then_some(Cause::Gate)
    }

    fn run(_: &Context, _: &[String]) -> u8 {
        0
    }

    /// A registry of one ported family, as a port adds it.
    fn registry(default: Impl) -> [Family; 1] {
        [Family {
            key: "fake",
            default,
            commands: &["fake"],
            refusal: refuse_the_verb_refused,
            run,
        }]
    }

    /// The decision as the record shows it.
    type Outcome = (Impl, Option<String>, Cause, Option<PathBuf>);

    /// An install at rest at `BUILD`, a user whose home is the default root, and an empty managed
    /// scope.
    struct Layout(PathBuf);

    impl Layout {
        fn new() -> Self {
            static NEXT: AtomicUsize = AtomicUsize::new(0);
            let base = std::env::temp_dir().join(format!(
                "lina-cli-decide-{}-{}",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            ));
            let layout = Self(base);
            layout.write("checkout/.git/HEAD", &format!("{BUILD}\n"));
            fs::create_dir_all(layout.home()).unwrap();
            fs::create_dir_all(layout.0.join("managed")).unwrap();
            layout
        }

        fn home(&self) -> PathBuf {
            self.0.join("user/.lina")
        }

        fn write(&self, relative: &str, text: &str) {
            let path = self.0.join(relative);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, text).unwrap();
        }

        fn env(&self) -> Vec<(String, OsString)> {
            vec![
                ("HOME".into(), self.0.join("user").into()),
                ("HERMES_MANAGED_DIR".into(), self.0.join("managed").into()),
            ]
        }

        fn decide_in(
            &self,
            install: &Install,
            args: &[OsString],
            env: Vec<(String, OsString)>,
            registry: &[Family],
        ) -> Outcome {
            let env: Env = env.into_iter().collect();
            let invocation = Invocation {
                args,
                env: &env,
                install,
                build_sha: BUILD,
            };
            let decision = decide(&invocation, registry);
            let route = match decision.route {
                Route::Python => Impl::Python,
                Route::Rust(family) => {
                    assert_eq!(family.key, registry[0].key);
                    Impl::Rust
                }
            };
            (
                route,
                decision.family.map(str::to_owned),
                decision.cause,
                decision.home,
            )
        }

        fn decide(&self, args: &[&str], registry: &[Family]) -> Outcome {
            let args: Vec<OsString> = args.iter().map(OsString::from).collect();
            let install = Install::of(&self.0.join("checkout/.hermes/bin/lina"));
            self.decide_in(&install, &args, self.env(), registry)
        }
    }

    impl Drop for Layout {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn handed_off(cause: Cause, family: Option<&str>, home: Option<PathBuf>) -> Outcome {
        (Impl::Python, family.map(str::to_owned), cause, home)
    }

    /// `cli.impl`, the family's default, its `cli.rust_families` entry, the arguments, and the
    /// route and cause the decision ends with.
    type SelectorRow = (
        Option<&'static str>,
        Impl,
        Option<&'static str>,
        &'static [&'static str],
        Impl,
        Cause,
    );

    #[rustfmt::skip]
    const SELECTOR_TABLE: &[SelectorRow] = &[
        (None, Impl::Rust, Some("rust"), &["fake"], Impl::Python, Cause::Default),
        (Some("Rust"), Impl::Rust, Some("rust"), &["fake"], Impl::Python, Cause::Default),
        (Some("python"), Impl::Rust, Some("rust"), &["fake"], Impl::Python, Cause::Selector),
        (Some("rust"), Impl::Rust, None, &["status"], Impl::Python, Cause::Unported),
        (Some("rust"), Impl::Rust, None, &[], Impl::Python, Cause::Unported),
        (Some("rust"), Impl::Python, None, &["fake"], Impl::Python, Cause::Default),
        (Some("rust"), Impl::Python, Some("Rust"), &["fake"], Impl::Python, Cause::Default),
        (Some("rust"), Impl::Python, Some("rust"), &["fake"], Impl::Rust, Cause::Selector),
        (Some("rust"), Impl::Rust, None, &["fake"], Impl::Rust, Cause::Selector),
        (Some("rust"), Impl::Rust, Some("python"), &["fake"], Impl::Python, Cause::Selector),
        (Some("rust"), Impl::Rust, None, &["fake", "refused"], Impl::Python, Cause::Gate),
        (Some("rust"), Impl::Python, Some("rust"), &["fake", "refused"], Impl::Python, Cause::Gate),
        (Some("python"), Impl::Rust, None, &["fake", "refused"], Impl::Python, Cause::Selector),
    ];

    #[test]
    fn the_selector_the_family_and_its_gate_choose_the_route() {
        for &(cli_impl, default, entry, args, route, cause) in SELECTOR_TABLE {
            let layout = Layout::new();
            let mut config = String::from("cli:\n");
            if let Some(cli_impl) = cli_impl {
                config += &format!("  impl: {cli_impl}\n");
            }
            if let Some(entry) = entry {
                config += &format!("  rust_families:\n    fake: {entry}\n");
            }
            layout.write("user/.lina/config.yaml", &config);
            let family = (args.first() == Some(&"fake") && cause != Cause::Unported)
                .then(|| "fake".to_owned());
            assert_eq!(
                layout.decide(args, &registry(default)),
                (route, family, cause, Some(layout.home())),
                "{cli_impl:?} {default:?} {entry:?} {args:?}"
            );
        }
    }

    #[test]
    fn a_launcher_switch_wins_over_every_other_step() {
        let layout = Layout::new();
        layout.write("checkout/.git/HEAD", &format!("{}\n", "1".repeat(40)));
        layout.write("user/.lina/config.yaml", "cli: {impl: rust}\ncli: {}\n");
        let args = [OsString::from("--run-module"), OsString::from("fake")];
        let install = Install::of(Path::new("/nowhere/lina"));
        assert_eq!(
            layout.decide_in(&install, &args, Vec::new(), &registry(Impl::Rust)),
            handed_off(Cause::LauncherSwitch, None, None)
        );
    }

    #[test]
    fn the_home_is_decided_before_the_install_state() {
        let layout = Layout::new();
        layout.write("checkout/.git/HEAD", &format!("{}\n", "1".repeat(40)));
        let fake = registry(Impl::Rust);
        let undecided = handed_off(Cause::HomeUndecided, Some("fake"), None);
        assert_eq!(layout.decide(&["-p", "missing", "fake"], &fake), undecided);
        let outside = Install::of(Path::new("/nowhere/lina"));
        let args = [OsString::from("fake")];
        assert_eq!(
            layout.decide_in(&outside, &args, layout.env(), &fake),
            undecided
        );
        let not_utf8 = [OsString::from_vec(b"f\xffke".to_vec())];
        let install = Install::of(&layout.0.join("checkout/.hermes/bin/lina"));
        assert_eq!(
            layout.decide_in(&install, &not_utf8, layout.env(), &fake),
            handed_off(Cause::HomeUndecided, None, None)
        );
        assert_eq!(
            layout.decide(&["fake"], &fake),
            handed_off(Cause::BuildMismatch, Some("fake"), Some(layout.home()))
        );
        layout.write("user/.lina/.env", "HERMES_HOME=/elsewhere\n");
        assert_eq!(layout.decide(&["fake"], &fake), undecided);
    }

    #[test]
    fn the_install_state_is_checked_before_the_selector() {
        let fake = registry(Impl::Rust);
        let layout = Layout::new();
        layout.write("user/.lina/config.yaml", "cli: {impl: rust}\ncli: {}\n");
        let unreadable = handed_off(Cause::ConfigUnreadable, Some("fake"), Some(layout.home()));
        assert_eq!(layout.decide(&["fake"], &fake), unreadable);
        layout.write("user/.lina/.container-mode", "backend=docker\n");
        let busy = handed_off(Cause::InstallBusy, Some("fake"), Some(layout.home()));
        assert_eq!(layout.decide(&["fake"], &fake), busy);
        layout.write("checkout/.git/HEAD", &format!("{}\n", "1".repeat(40)));
        let mismatch = handed_off(Cause::BuildMismatch, Some("fake"), Some(layout.home()));
        assert_eq!(layout.decide(&["fake"], &fake), mismatch);
    }
}
