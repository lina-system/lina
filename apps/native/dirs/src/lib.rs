// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
//! The two functions of the `dirs` crate that `zed-font-kit` calls, with the results of its version 6 on macOS and iOS.
//! `[patch.crates-io]` in the workspace manifest says why this stands in for it.
#![cfg(unix)]

use std::env;
use std::ffi::OsString;
use std::path::PathBuf;

/// The folder `HOME` names. When it is unset or empty, the account's home folder, or none on iOS.
pub fn home_dir() -> Option<PathBuf> {
    let named = env::var_os("HOME").filter(|home| !home.is_empty());
    named.or_else(account_home).map(PathBuf::from)
}

/// Only for Apple systems: elsewhere the folder is another one, and no build asks for it.
#[cfg(any(target_os = "macos", target_os = "ios"))]
pub fn data_dir() -> Option<PathBuf> {
    home_dir().map(|home| home.join("Library/Application Support"))
}

#[cfg(target_os = "ios")]
fn account_home() -> Option<OsString> {
    None
}

#[cfg(not(target_os = "ios"))]
fn account_home() -> Option<OsString> {
    use std::ffi::CStr;
    use std::mem::MaybeUninit;
    use std::os::unix::ffi::OsStringExt;
    use std::ptr;

    const LARGEST: usize = 1 << 20;
    let mut texts = vec![0; 1024];
    loop {
        let mut entry = MaybeUninit::<libc::passwd>::uninit();
        let mut found = ptr::null_mut();
        // SAFETY: every pointer is valid for the call, and the length is that of `texts`.
        let status = unsafe {
            libc::getpwuid_r(
                libc::getuid(),
                entry.as_mut_ptr(),
                texts.as_mut_ptr(),
                texts.len(),
                &mut found,
            )
        };
        if status == libc::ERANGE && texts.len() < LARGEST {
            texts.resize(texts.len() * 2, 0);
            continue;
        }
        if status != 0 || found.is_null() {
            return None;
        }
        // SAFETY: `found` points to `entry`, which the call filled. Its texts end in NUL and lie in `texts`.
        let home = unsafe { CStr::from_ptr((*found).pw_dir) }.to_bytes().to_vec();
        return (!home.is_empty()).then(|| OsString::from_vec(home));
    }
}
