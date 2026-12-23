//! Which nodes this core works with (docs/development/versioning.md, "The upgrade promise"): those of its own release
//! and of the release before it. Joining, polling and handing out work all ask here.

/// Longer than any version LINA builds; a refusal repeats the version in logs and in the node list.
const LONGEST: usize = 64;

/// Whether a node of `build` gets new work from this core.
pub(crate) fn takes(build: &str) -> bool {
    refusal(Some(build)).is_none()
}

/// Why this core refuses a node of `build`, and what to upgrade. A node older than `0.1.0-alpha.1` polls with no build.
pub(crate) fn refusal(build: Option<&str>) -> Option<String> {
    against(crate::VERSION, build)
}

fn against(core: &str, build: Option<&str>) -> Option<String> {
    let Some(build) = build else {
        return Some(format!(
            "the node reports no version, so it is too old for this core ({core}). Upgrade the node to the core's release"
        ));
    };
    let (Some(here), Some(node)) = (place(core), place(build)) else {
        return Some(format!(
            "the node reports a version this core ({core}) does not know. Install the core's release on the node"
        ));
    };
    if node.ahead_of(here) {
        Some(format!(
            "the node ({build}) is ahead of the core ({core}). Upgrade the core first, then the nodes"
        ))
    } else if node.releases_to(here) > 1 {
        Some(format!(
            "the node ({build}) is more than one release behind the core ({core}). Upgrade the node to the core's release"
        ))
    } else {
        None
    }
}

/// The last release a build stands on. Its line counts the `0.0.1` alphas as 0, the alphas of `0.1.0` as 1 and `0.M.P`
/// as M + 1. `step` counts the releases of the line before it; `None` when the version does not tell the last release,
/// as in `0.3.0-dev.5000`, which follows the last fix release of `0.2`, whichever that is.
#[derive(Clone, Copy)]
struct Place {
    line: u64,
    step: Option<u64>,
}

impl Place {
    fn ahead_of(self, core: Self) -> bool {
        self.line > core.line
            || (self.line == core.line
                && matches!((self.step, core.step), (Some(node), Some(core)) if node > core))
    }

    /// How many releases lead from this build to `core`, counting only those the two versions prove.
    fn releases_to(self, core: Self) -> u64 {
        match core.line - self.line {
            0 => self
                .step
                .zip(core.step)
                .map_or(0, |(node, core)| core - node),
            lines => lines + core.step.unwrap_or_default(),
        }
    }
}

fn place(version: &str) -> Option<Place> {
    let known = |byte: u8| byte.is_ascii_alphanumeric() || b".+-".contains(&byte);
    if version.len() > LONGEST || !version.bytes().all(known) {
        return None;
    }
    let version = version.split('+').next()?;
    let (release, before) = match version.split_once('-') {
        Some((release, before)) => (release, Some(before)),
        None => (version, None),
    };
    let numbers: Option<Vec<u64>> = release.split('.').map(number).collect();
    let (line, step) = match (numbers?.as_slice(), before) {
        ([0, 0, _], _) => (0, None),
        ([0, 1, 0], Some(before)) => match before.strip_prefix("alpha.") {
            // No alpha.0 is released: its builds stand on the last 0.0.1 alpha.
            Some(alpha) => match number(alpha.split('.').next()?)?.checked_sub(1) {
                Some(step) => (1, Some(step)),
                None => (0, None),
            },
            None => (1, None),
        },
        ([0, minor, patch], None) => (minor + 1, Some(*patch)),
        ([0, minor, patch], Some(_)) => match patch.checked_sub(1) {
            Some(step) => (minor + 1, Some(step)),
            None => (*minor, None),
        },
        _ => return None,
    };
    Some(Place { line, step })
}

fn number(text: &str) -> Option<u64> {
    text.parse::<u32>().ok().map(u64::from)
}

#[cfg(test)]
mod tests {
    use super::{against, refusal};

    #[test]
    fn a_core_works_with_its_own_release_and_the_one_before() {
        let (node, core) = ("Upgrade the node", "Upgrade the core");
        for (here, build, upgrade) in [
            ("0.1.0-alpha.3", "0.1.0-alpha.3", None),
            ("0.1.0-alpha.3", "0.1.0-alpha.2", None),
            ("0.1.0-alpha.3", "0.1.0-alpha.1", Some(node)),
            ("0.1.0-alpha.3", "0.1.0-alpha.4", Some(core)),
            ("0.1.0-alpha.10", "0.1.0-alpha.9", None),
            // A build that is not a release counts as the last release it is built on.
            ("0.1.0-alpha.3", "0.1.0-alpha.3.dev.4400+abc", None),
            ("0.1.0-alpha.3", "0.1.0-alpha.2.nightly.20261220", None),
            ("0.1.0-alpha.3", "0.1.0-alpha.1.dev.4400+abc", Some(node)),
            ("0.1.0-alpha.3.dev.9+a", "0.1.0-alpha.3.dev.10+b", None),
            ("0.1.0-alpha.3.dev.9+a", "0.1.0-alpha.2", None),
            ("0.1.0-alpha.3.dev.9+a", "0.1.0-alpha.4", Some(core)),
            // The first alpha of 0.1.0 follows the 0.0.1 alphas.
            ("0.1.0-alpha.1", "0.0.1-alpha.1.1", None),
            ("0.1.0-alpha.1", "0.1.0-alpha.0.dev.4310+abc", None),
            ("0.1.0-alpha.2", "0.0.1-alpha.1.1", Some(node)),
            // The versions do not say which alpha or fix release was the last of its line.
            ("0.1.0", "0.1.0-alpha.9", None),
            ("0.1.0", "0.0.1-alpha.1.1", Some(node)),
            ("0.1.1", "0.1.0", None),
            ("0.1.1", "0.1.0-alpha.9", Some(node)),
            ("0.2.0", "0.1.3", None),
            ("0.2.0", "0.1.0-alpha.9", Some(node)),
            ("0.2.2", "0.2.0", Some(node)),
            ("0.2.0", "0.2.1", Some(core)),
            ("0.2.0", "0.2.0-rc.1", None),
            ("0.2.0-rc.1", "0.2.0", Some(core)),
            ("0.1.2", "0.2.0-dev.5000+abc", None),
            ("0.2.1", "0.2.0-dev.5000+abc", Some(node)),
            ("0.2.1-dev.5000+abc", "0.2.0", None),
            ("0.3.0-dev.5000+abc", "0.2.4", None),
            ("0.3.0", "0.1.0", Some(node)),
        ] {
            let said = against(here, Some(build));
            assert_eq!(said.is_some(), upgrade.is_some(), "{here} {build} {said:?}");
            assert!(
                said.unwrap_or_default().contains(upgrade.unwrap_or("")),
                "{here} {build}"
            );
        }
        assert!(refusal(Some(crate::VERSION)).is_none());
    }

    #[test]
    fn a_version_that_cannot_be_placed_is_refused_and_not_repeated() {
        for build in ["", "obsolete", "0.1", "1.0.0", "0.1.0-alpha.x", "0.1.0\n"] {
            let said = against("0.1.0-alpha.3", Some(build)).unwrap();
            assert!(said.contains("does not know"), "{build:?} {said}");
        }
        let long = format!("0.1.0-alpha.3.{}", "x".repeat(64));
        assert!(
            !against("0.1.0-alpha.3", Some(&long))
                .unwrap()
                .contains("xx")
        );
        assert!(
            against("0.1.0-alpha.3", None)
                .unwrap()
                .contains("Upgrade the node")
        );
    }
}
