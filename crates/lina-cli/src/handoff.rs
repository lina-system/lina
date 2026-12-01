//! The handoff: the entry replaces itself with the Python entry.

use std::ffi::{CString, OsString, c_char, c_int};
use std::fs;
use std::io::{self, Write};
use std::iter;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::MetadataExt;
use std::path::Path;
use std::ptr;

// std's `Command::exec` is `execvp`: it resets SIGPIPE first, and on glibc and macOS it runs a
// file with no interpreter line through /bin/sh. `execv` keeps what the caller set and runs only
// what the kernel accepts.
unsafe extern "C" {
    fn execv(path: *const c_char, argv: *const *const c_char) -> c_int;
}

/// Replaces this process with `python_entry`. Returns the exit status only when the target cannot
/// start, or is the entry at `exe` itself, which would hand off to itself forever.
pub fn exec(python_entry: &Path, exe: &Path, args: &[OsString]) -> u8 {
    let error = if same_file(python_entry, exe) {
        "it is this entry".to_owned()
    } else {
        replace(python_entry, args).to_string()
    };
    let _ = writeln!(
        io::stderr(),
        "lina: cannot start the Python entry {}: {error}",
        python_entry.display()
    );
    2
}

/// Runs `path` with `path` as argv[0] and `args` after it, in this process's environment.
/// Returns only when the exec fails.
fn replace(path: &Path, args: &[OsString]) -> io::Error {
    let strings = iter::once(path.as_os_str())
        .chain(args.iter().map(OsString::as_os_str))
        .map(|arg| CString::new(arg.as_bytes()))
        .collect::<Result<Vec<_>, _>>();
    let strings = match strings {
        Ok(strings) => strings,
        Err(error) => return io::Error::new(io::ErrorKind::InvalidInput, error),
    };
    let argv: Vec<*const c_char> = strings
        .iter()
        .map(|arg| arg.as_ptr())
        .chain(iter::once(ptr::null()))
        .collect();
    // SAFETY: every pointer in `argv` but the last points to a NUL-terminated string in `strings`,
    // which outlives the call, and the last is the null pointer that ends the list.
    unsafe { execv(argv[0], argv.as_ptr()) };
    io::Error::last_os_error()
}

fn same_file(a: &Path, b: &Path) -> bool {
    match (fs::metadata(a), fs::metadata(b)) {
        (Ok(a), Ok(b)) => (a.dev(), a.ino()) == (b.dev(), b.ino()),
        _ => false,
    }
}
