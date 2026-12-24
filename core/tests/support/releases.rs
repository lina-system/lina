//! The releases before this core, by their notes in `docs/releases`.

use semver::Version;

/// The release before the one this core is built on.
pub fn previous() -> String {
    let core = Version::parse(lina_core::VERSION).unwrap();
    let notes = concat!(env!("CARGO_MANIFEST_DIR"), "/../docs/releases");
    let mut made: Vec<Version> = std::fs::read_dir(notes)
        .unwrap()
        .filter_map(|entry| {
            let name = entry.unwrap().file_name().into_string().unwrap();
            Version::parse(name.strip_suffix(".md")?).ok()
        })
        .filter(|release| release.cmp_precedence(&core).is_le())
        .collect();
    made.sort();
    made[made.len() - 2].to_string()
}
