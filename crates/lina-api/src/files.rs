// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
//! The files in the work folder of the agent that a message can name.

use std::cmp::Reverse;
use std::ffi::OsString;
use std::fs::{FileType, read_dir};
use std::path::{Path, PathBuf};

/// How many entries are looked at, so that a huge folder cannot hold up the answer.
const LOOKED_AT: usize = 5000;
const LISTED: usize = 50;
const LEFT_OUT: [&str; 2] = ["node_modules", "target"];

/// The paths below `folder` that contain `part` in any case, in the order of the paths. It neither
/// follows nor lists a link.
pub(crate) fn matching(folder: &Path, part: &str) -> Vec<String> {
    let part = part.to_lowercase();
    let mut left = LOOKED_AT;
    let mut found = vec![];
    let mut open = vec![(PathBuf::new(), entries(folder, &mut left))];
    while let Some((at, inside)) = open.last_mut() {
        let Some((name, kind)) = inside.pop() else {
            open.pop();
            continue;
        };
        // A path that is no text cannot be sent.
        let path = at.join(&name);
        let Some(shown) = path.to_str() else {
            continue;
        };
        if kind.is_dir() {
            let hidden = name.as_encoded_bytes().starts_with(b".");
            if !hidden && !LEFT_OUT.iter().any(|left_out| name == *left_out) {
                let inside = entries(&folder.join(&path), &mut left);
                open.push((path, inside));
            }
        } else if kind.is_file() && shown.to_lowercase().contains(&part) {
            found.push(shown.to_owned());
            if found.len() == LISTED {
                break;
            }
        }
    }
    found
}

/// What is in a folder, the last name first. One that cannot be read is empty. A folder sorts with
/// the slash that its paths go on with, so that `a.txt` comes before `a/b` as in the whole paths.
fn entries(folder: &Path, left: &mut usize) -> Vec<(OsString, FileType)> {
    let read = read_dir(folder).into_iter().flatten().take(*left);
    let read: Vec<_> = read.collect();
    *left -= read.len();
    let named = read.into_iter().flatten();
    let named = named.filter_map(|entry| Some((entry.file_name(), entry.file_type().ok()?)));
    let mut named: Vec<_> = named.collect();
    named.sort_by_cached_key(|(name, kind)| {
        let mut key = name.clone();
        if kind.is_dir() {
            key.push("/");
        }
        Reverse(key)
    });
    named
}
