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
        .filter(|release| {
            release.pre.is_empty()
                && release.build.is_empty()
                && *release >= Version::new(0, 0, 1)
                && release.cmp_precedence(&core).is_le()
        })
        .collect();
    let first = Version::new(0, 0, 1);
    if core >= first && !made.contains(&first) {
        made.push(first);
    }
    made.sort();
    // Until there is a previous stable release, exercise the test-tools upgrade fixture.
    match made.as_slice() {
        [.., previous, _] => previous.to_string(),
        _ => "0.0.1+fixture".to_owned(),
    }
}
