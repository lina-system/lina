//! Which nodes this core works with (docs/development/versioning.md, "The upgrade promise"): those of its own release
//! get work, and those of the release before it only finish what they have. Joining, polling and handing out work all
//! ask here.

use semver::Version;

/// The first stable release and later releases with notes in `docs/releases` (`core/build.rs`). Numbers alone cannot tell
/// how many fixes shipped before the next minor or major release.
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
    // Integration suites exercise an upgrade even before two stable releases exist.
    // Only the test binary sees the fixture from tests/support/releases.rs.
    #[cfg(feature = "test-tools")]
    if build == Some("0.0.1+fixture") {
        return against("0.0.2", &["0.0.1", "0.0.2"], build);
    }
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
    if (node.major, node.minor, node.patch) == (0, 0, 0)
        || node.pre.split('.').next() == Some("alpha")
    {
        return refused(format!(
            "the node ({build}) is outside this core's release line ({core}). Upgrade the node to the core's release"
        ));
    }
    let here = version(core);
    let made_by = |build: &Version| {
        let made = |release: &&&str| version(release).cmp_precedence(build).is_le();
        releases.iter().filter(made).count()
    };
    let (here_made, node_made) = (made_by(&here), made_by(&node));
    if last_release(&node).is_some_and(|last| last.cmp_precedence(&here).is_gt()) {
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

/// A node may know releases missing from this core's list. A preview proves only the
/// preceding patch, minor or major has shipped. The first release has no predecessor.
fn last_release(build: &Version) -> Option<Version> {
    if build.pre.is_empty() {
        return Some(build.clone());
    }
    Some(match (build.major, build.minor, build.patch) {
        (0, 0, 0 | 1) => return None,
        (0, 1, 0) | (1, 0, 0) => Version::new(0, 0, 1),
        (major, 0, 0) => Version::new(major - 1, 0, 0),
        (major, minor, 0) => Version::new(major, minor - 1, 0),
        (major, minor, patch) => Version::new(major, minor, patch - 1),
    })
}

#[cfg(test)]
mod tests {
    use super::{RELEASES, Version, against, takes, version};

    const HISTORY: [&str; 15] = [
        "0.0.1", "0.0.2", "0.0.3", "0.1.0", "0.1.1", "0.1.2", "0.1.3", "0.2.0", "0.2.1", "0.2.2",
        "0.3.0", "1.0.0", "1.0.1", "1.1.0", "2.0.0",
    ];

    #[test]
    fn a_core_gives_work_to_its_own_release_and_refuses_all_but_the_one_before() {
        let (node, core) = ("Upgrade the node", "Upgrade the core");
        let last = "no new work until it is upgraded";
        for (here, build, upgrade) in [
            // No release has shipped yet. Preview order alone must not split the window.
            ("0.0.1-dev", "0.0.1-dev+abcdef1234", None),
            ("0.0.1-dev.9+a", "0.0.1-dev.10+b", None),
            ("0.0.1-dev", "0.0.1-nightly.20261226", None),
            ("0.0.1-dev", "0.0.1-rc.1", None),
            ("0.0.1-rc.1", "0.0.1-dev", None),
            ("0.0.1-rc.1", "0.0.1", Some(core)),
            ("0.0.1-rc.1", "0.0.2-dev", Some(core)),
            ("0.0.1", "0.0.1", None),
            ("0.0.1", "0.0.1-rc.1", Some(last)),
            ("0.0.1", "0.0.2-dev", None),
            ("0.0.1", "0.0.3-dev", Some(core)),
            ("0.0.3", "0.0.3", None),
            ("0.0.3", "0.0.2", Some(last)),
            ("0.0.3", "0.0.1", Some(node)),
            ("0.0.3", "0.0.4", Some(core)),
            ("0.0.3", "0.0.4-dev.4400+abc", None),
            ("0.0.3", "0.0.3-nightly.20261220", Some(last)),
            ("0.0.3", "0.0.2-dev.4400+abc", Some(node)),
            ("0.0.3-dev.9+a", "0.0.1", Some(last)),
            ("0.0.3-dev.9+a", "0.0.3", Some(core)),
            // Across lines only the last release of the line before is one release behind.
            ("0.1.0", "0.0.3", Some(last)),
            ("0.1.0", "0.0.2", Some(node)),
            ("0.1.0", "0.0.1", Some(node)),
            ("0.1.1", "0.1.0", Some(last)),
            ("0.1.1", "0.0.3", Some(node)),
            ("0.2.0", "0.1.3", Some(last)),
            ("0.2.0", "0.1.2", Some(node)),
            ("0.2.0", "0.1.1", Some(node)),
            ("0.2.0", "0.1.0", Some(node)),
            ("0.2.0", "0.0.3", Some(node)),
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
            // A development build or a candidate counts as the last known stable release.
            ("0.1.0-dev.5000+a", "0.1.0-dev.5001+b", None),
            ("0.1.0-dev.5001+b", "0.1.0-dev.5000+a", None),
            ("0.1.0-rc.1", "0.1.0-rc.2", None),
            ("0.1.0-rc.2", "0.1.0-rc.1", None),
            ("0.1.0-dev.5000+a", "0.1.0-rc.1", None),
            ("0.1.0-rc.1", "0.1.0-dev.5000+a", None),
            ("0.0.3", "0.1.0-dev.5000+a", None),
            ("0.1.0-dev.5000+a", "0.0.3", None),
            ("0.1.0-dev.5000+a", "0.0.2", Some(last)),
            ("0.1.0-rc.1", "0.1.0", Some(core)),
            ("0.1.0", "0.1.0-rc.1", Some(last)),
            ("0.3.0", "1.0.0-dev", None),
            ("0.3.0", "1.0.0", Some(core)),
            ("0.3.0", "2.0.0-dev", Some(core)),
            ("1.0.0", "0.3.0", Some(last)),
            ("1.0.0", "0.2.2", Some(node)),
            ("1.0.1", "1.0.0", Some(last)),
            ("1.1.0", "2.0.0-rc.1", None),
            ("2.0.0", "1.1.0", Some(last)),
            ("2.0.0", "1.0.1", Some(node)),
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
        let fixes = ["0.0.10", "0.0.8", "0.0.9"];
        assert!(!against("0.0.10", &fixes, Some("0.0.9")).unwrap().refused);
        assert!(against("0.0.10", &fixes, Some("0.0.8")).unwrap().refused);
        assert!(takes(crate::VERSION));
    }

    #[test]
    fn the_window_counts_only_stable_notes_and_includes_a_tagged_core() {
        assert!(RELEASES.contains(&"0.0.1"));
        for release in RELEASES {
            let release = version(release);
            assert!(release.pre.is_empty() && release.build.is_empty());
            assert!(release >= version("0.0.1"));
        }
        if version(crate::VERSION).pre.is_empty() {
            assert!(RELEASES.contains(&crate::VERSION), "{RELEASES:?}");
        }
    }

    #[test]
    fn builds_target_the_manifest_release_and_sort_before_it() {
        let target = version(env!("CARGO_PKG_VERSION"));
        let own = version(crate::VERSION);
        assert!(target >= version("0.0.1") && target.pre.is_empty() && target.build.is_empty());
        assert_eq!(Version::new(own.major, own.minor, own.patch), target);
        let builds = [
            "0.0.1-dev",
            "0.0.1-dev.9+abc",
            "0.0.1-dev.10+def",
            "0.0.1-nightly.20261226",
            "0.0.1-rc.1",
            "0.0.1-rc.2",
            "0.0.1",
            "0.0.2-dev",
        ];
        for pair in builds.windows(2) {
            assert!(version(pair[0]).cmp_precedence(&version(pair[1])).is_lt());
        }
        assert!(
            version("0.0.1-dev+abc")
                .cmp_precedence(&version("0.0.1-dev"))
                .is_eq()
        );
    }

    #[test]
    fn a_version_that_cannot_be_placed_is_refused_and_not_repeated() {
        let said = |build| {
            let limit = against("0.0.1-dev", &[], build).unwrap();
            assert!(limit.refused, "{limit:?}");
            limit.reason
        };
        for build in ["", "obsolete", "0.1", "0.1.0\n"] {
            assert!(said(Some(build)).contains("does not know"), "{build:?}");
        }
        for build in ["0.0.1", "1.0.0"] {
            assert!(said(Some(build)).contains("Upgrade the core"), "{build}");
        }
        for build in [
            "0.0.0",
            "0.0.0-dev",
            "0.0.1-alpha.1",
            "0.0.1-alpha.1.1",
            "0.1.0-alpha.2",
            "0.1.0-alpha.2.dev.9+abc",
            "0.1.0-alpha.2.nightly.20261220",
            "0.1.0-alpha.x",
        ] {
            assert!(said(Some(build)).contains("Upgrade the node"), "{build}");
        }
        let long = format!("0.0.1-dev+{}", "x".repeat(64));
        assert!(!said(Some(&long)).contains("xx"));
        assert!(said(None).contains("Upgrade the node"));
    }
}
