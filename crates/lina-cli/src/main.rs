//! The `lina` binary.
//!
//! It starts without std's runtime, which opens `/dev/null` on a closed standard stream and
//! ignores SIGPIPE before `main`. Python then gets the streams of the invocation as they are, and
//! a closed one stays closed.
#![cfg_attr(not(test), no_main)]

#[cfg(not(test))]
#[unsafe(no_mangle)]
extern "C" fn main(argc: std::ffi::c_int, argv: *const *const std::ffi::c_char) -> std::ffi::c_int {
    use std::ffi::{CStr, OsStr};
    use std::os::unix::ffi::OsStrExt;

    // std fills `args_os` without its runtime only on glibc.
    let args = (1..usize::try_from(argc).unwrap_or(0))
        .map(|at| {
            // SAFETY: the C runtime passes `argc` pointers to NUL-terminated strings.
            let arg = unsafe { CStr::from_ptr(*argv.add(at)) };
            OsStr::from_bytes(arg.to_bytes()).to_owned()
        })
        .collect();
    std::process::exit(lina_cli::main(args).into())
}
