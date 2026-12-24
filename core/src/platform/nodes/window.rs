//! Which nodes this core works with (docs/development/versioning.md, "The upgrade promise"): those of its own release
//! get work, and those of the release before it only finish what they have. Joining, polling and handing out work all
//! ask here.

use semver::{Prerelease, Version};

/// Every release with notes in `docs/releases`, which each release adds before its tag (`core/build.rs`). Two versions
/// alone do not tell how many alphas or fix releases lie between them.
const RELEASES: &[&str] = &include!(concat!(env!("OUT_DIR"), "/releases.rs"));

/// Longer than any version LINA builds; a refusal repeats the version in logs and in the node list.
const LONGEST: usize = 64;

/// Why a node gets no new work from this core, and what to upgrade.
#[derive(Debug)]
pub(crate) struct Limit {
    pub reason: String,
    /// The node may not join or poll either. Otherwise it is one release behind.
    pub refused: bool,
}

/// Whether a node of `build` gets new work from this core.
pub(crate) fn takes(build: &str) -> bool {
    limit(Some(build)).is_none()
}

/// Why this core refuses a node of `build`.
pub(crate) fn refusal(build: Option<&str>) -> Option<String> {
    limit(build).filter(|l| l.refused).map(|l| l.reason)
}

/// What holds a node of `build` back. A node older than `0.1.0-alpha.1` polls with no build.
pub(crate) fn limit(build: Option<&str>) -> Option<Limit> {
    against(crate::VERSION, RELEASES, build)
}

fn against(core: &str, releases: &[&str], build: Option<&str>) -> Option<Limit> {
    let refused = |reason| {
        Some(Limit {
            reason,
            refused: true,
        })
    };
    let Some(build) = build else {
        return refused(format!(
            "the node reports no version, so it is too old for this core ({core}). Upgrade the node to the core's release"
        ));
    };
    let known = Version::parse(build).ok();
    let Some(node) = known.filter(|_| build.len() <= LONGEST) else {
        return refused(format!(
            "the node reports a version this core ({core}) does not know. Install the core's release on the node"
        ));
    };
    let here = version(core);
    let made_by = |build: &Version| {
        let made = |release: &&&str| version(release).cmp_precedence(build).is_le();
        releases.iter().filter(made).count()
    };
    let (here_made, node_made) = (made_by(&here), made_by(&node));
    if last_release(&node, releases).cmp_precedence(&here).is_gt() {
        refused(format!(
            "the node ({build}) is ahead of the core ({core}). Upgrade the core first, then the nodes"
        ))
    } else if here_made > node_made + 1 {
        refused(format!(
            "the node ({build}) is more than one release behind the core ({core}). Upgrade the node to the core's release"
        ))
    } else if here_made > node_made {
        Some(Limit {
            reason: format!(
                "the node ({build}) is one release behind the core ({core}). It gets no new work until it is upgraded to the core's release"
            ),
            refused: false,
        })
    } else {
        None
    }
}

fn version(own: &str) -> Version {
    Version::parse(own).expect("LINA's own versions are Semantic Versions")
}

/// The newest release that `build` itself proves was made: `0.1.0-alpha.3` for `0.1.0-alpha.3.dev.9`, `0.2.0` for
/// `0.2.1-dev.9` and for `0.3.0-dev.9`, whatever fix releases came between. A node can be newer than this core's list.
/// Only a build of `0.1.0` after its alphas does not name one, so it counts as the last alpha of the list, and every
/// alpha core accepts it.
fn last_release(build: &Version, releases: &[&str]) -> Version {
    if build.pre.is_empty() {
        return build.clone();
    }
    match (build.major, build.minor, build.patch) {
        (0, 1, 0) if !build.pre.starts_with("alpha") => releases
            .iter()
            .map(|release| version(release))
            .filter(|release| release.pre.starts_with("alpha") && release.minor == 1)
            .max()
            .expect("0.1.0 follows its alphas"),
        (0, 1, 0) => {
            let alpha: Vec<&str> = build.pre.split('.').take(2).collect();
            let pre = Prerelease::new(&alpha.join(".")).expect("a part of a valid pre-release");
            Version {
                pre,
                ..build.clone()
            }
        }
        (0, 0, _) | (_, 0, 0) => build.clone(),
        (major, minor, 0) => Version::new(major, minor - 1, 0),
        (major, minor, patch) => Version::new(major, minor, patch - 1),
    }
}

#[cfg(test)]
mod tests {
    use super::{RELEASES, against, takes, version};

    const HISTORY: [&str; 19] = [
        "0.0.1-alpha.1",
        "0.0.1-alpha.1.1",
        "0.1.0-alpha.1",
        "0.1.0-alpha.2",
        "0.1.0-alpha.3",
        "0.1.0-alpha.4",
        "0.1.0-alpha.5",
        "0.1.0-alpha.6",
        "0.1.0-alpha.7",
        "0.1.0-alpha.8",
        "0.1.0-alpha.9",
        "0.1.0",
        "0.1.1",
        "0.1.2",
        "0.1.3",
        "0.2.0",
        "0.2.1",
        "0.2.2",
        "0.3.0",
    ];

    #[test]
    fn a_core_gives_work_to_its_own_release_and_refuses_all_but_the_one_before() {
        let (node, core) = ("Upgrade the node", "Upgrade the core");
        let last = "no new work until it is upgraded";
        for (here, build, upgrade) in [
            ("0.1.0-alpha.3", "0.1.0-alpha.3", None),
            ("0.1.0-alpha.3", "0.1.0-alpha.2", Some(last)),
            ("0.1.0-alpha.3", "0.1.0-alpha.1", Some(node)),
            ("0.1.0-alpha.3", "0.1.0-alpha.4", Some(core)),
            // A build that is not a release counts as the last release it is built on.
            ("0.1.0-alpha.3", "0.1.0-alpha.3.dev.4400+abc", None),
            (
                "0.1.0-alpha.3",
                "0.1.0-alpha.2.nightly.20261220",
                Some(last),
            ),
            ("0.1.0-alpha.3", "0.1.0-alpha.1.dev.4400+abc", Some(node)),
            ("0.1.0-alpha.3.dev.9+a", "0.1.0-alpha.3.dev.10+b", None),
            ("0.1.0-alpha.3.dev.9+a", "0.1.0-alpha.2", Some(last)),
            ("0.1.0-alpha.3.dev.9+a", "0.1.0-alpha.4", Some(core)),
            // The first alpha of 0.1.0 follows the 0.0.1 alphas.
            ("0.1.0-alpha.1", "0.0.1-alpha.1.1", Some(last)),
            ("0.1.0-alpha.1", "0.1.0-alpha.0.dev.4310+abc", Some(last)),
            ("0.1.0-alpha.2", "0.0.1-alpha.1.1", Some(node)),
            // Across lines only the last release of the line before is one release behind.
            ("0.1.0", "0.1.0-alpha.9", Some(last)),
            ("0.1.0", "0.1.0-alpha.9.dev.4900+abc", Some(last)),
            ("0.1.0", "0.1.0-alpha.8", Some(node)),
            ("0.1.0", "0.1.0-alpha.1", Some(node)),
            ("0.1.0", "0.0.1-alpha.1.1", Some(node)),
            ("0.1.1", "0.1.0", Some(last)),
            ("0.1.1", "0.1.0-alpha.9", Some(node)),
            ("0.2.0", "0.1.3", Some(last)),
            ("0.2.0", "0.1.2", Some(node)),
            ("0.2.0", "0.1.1", Some(node)),
            ("0.2.0", "0.1.0", Some(node)),
            ("0.2.0", "0.1.0-alpha.9", Some(node)),
            ("0.2.2", "0.2.0", Some(node)),
            ("0.2.0", "0.2.1", Some(core)),
            ("0.2.0", "0.2.0-rc.1", Some(last)),
            ("0.2.0-rc.1", "0.2.0", Some(core)),
            ("0.1.2", "0.2.0-dev.5000+abc", None),
            ("0.2.1", "0.2.0-dev.5000+abc", Some(node)),
            ("0.2.1-dev.5000+abc", "0.2.0", None),
            ("0.3.0-dev.5000+abc", "0.2.1", Some(last)),
            ("0.3.0-dev.5000+abc", "0.2.0", Some(node)),
            // A fix release made after this build is not in its list.
            ("0.3.0-dev.5000+abc", "0.2.4", None),
            ("0.3.0", "0.1.0", Some(node)),
            // A development build or a candidate of 0.1.0 counts as the last alpha.
            ("0.1.0-dev.5000+a", "0.1.0-dev.5001+b", None),
            ("0.1.0-dev.5001+b", "0.1.0-dev.5000+a", None),
            ("0.1.0-rc.1", "0.1.0-rc.2", None),
            ("0.1.0-rc.2", "0.1.0-rc.1", None),
            ("0.1.0-dev.5000+a", "0.1.0-rc.1", None),
            ("0.1.0-rc.1", "0.1.0-dev.5000+a", None),
            ("0.1.0-alpha.9", "0.1.0-dev.5000+a", None),
            ("0.1.0-dev.5000+a", "0.1.0-alpha.9", None),
            ("0.1.0-dev.5000+a", "0.1.0-alpha.8", Some(last)),
            ("0.1.0-rc.1", "0.1.0", Some(core)),
            ("0.1.0", "0.1.0-rc.1", Some(last)),
        ] {
            // A core knows the releases made before it.
            let made = |release: &&str| version(release).cmp_precedence(&version(here)).is_le();
            let releases: Vec<&str> = HISTORY.into_iter().filter(made).collect();
            let said = against(here, &releases, Some(build));
            assert_eq!(said.is_some(), upgrade.is_some(), "{here} {build} {said:?}");
            if let (Some(said), Some(upgrade)) = (said, upgrade) {
                assert!(said.reason.contains(upgrade), "{here} {build} {said:?}");
                assert_eq!(said.refused, upgrade != last, "{here} {build} {said:?}");
            }
        }
        let alphas = ["0.1.0-alpha.8", "0.1.0-alpha.9", "0.1.0-alpha.10"];
        assert!(
            !against(alphas[2], &alphas, Some(alphas[1]))
                .unwrap()
                .refused
        );
        assert!(
            against(alphas[2], &alphas, Some(alphas[0]))
                .unwrap()
                .refused
        );
        assert!(takes(crate::VERSION));
    }

    /// During the alpha `Cargo.toml` holds the last release, so a release without notes would shift the window.
    #[test]
    fn the_release_this_core_is_built_on_is_in_its_list() {
        for release in RELEASES {
            version(release);
        }
        let own = env!("CARGO_PKG_VERSION");
        assert!(
            !own.contains('-') || RELEASES.contains(&own),
            "{RELEASES:?}"
        );
    }

    #[test]
    fn a_version_that_cannot_be_placed_is_refused_and_not_repeated() {
        let said = |build| {
            let limit = against("0.1.0-alpha.3", &HISTORY[..5], build).unwrap();
            assert!(limit.refused, "{limit:?}");
            limit.reason
        };
        for build in ["", "obsolete", "0.1", "0.1.0\n"] {
            assert!(said(Some(build)).contains("does not know"), "{build:?}");
        }
        for build in ["1.0.0", "0.1.0-alpha.x"] {
            assert!(said(Some(build)).contains("Upgrade the core"), "{build}");
        }
        let long = format!("0.1.0-alpha.3.{}", "x".repeat(64));
        assert!(!said(Some(&long)).contains("xx"));
        assert!(said(None).contains("Upgrade the node"));
    }
}
