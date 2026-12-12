//! Where one `scp` or `rsync` call copies to (lina#574): its last operand, read past each option's value.

use super::send::words;

/// rsync's long options that take their value as the next word.
#[rustfmt::skip]
const RSYNC_LONG_VALUES: &[&str] = &[
    "exclude", "include", "exclude-from", "include-from", "files-from", "filter", "rsh", "rsync-path", "log-file",
    "log-file-format", "out-format", "partial-dir", "temp-dir", "compare-dest", "copy-dest", "link-dest", "backup-dir",
    "suffix", "chmod", "chown", "usermap", "groupmap", "timeout", "contimeout", "port", "sockopts", "password-file",
    "bwlimit", "max-size", "min-size", "max-delete", "block-size", "checksum-choice", "compress-choice",
    "compress-level", "skip-compress", "iconv", "modify-window", "info", "debug", "stop-at", "time-limit", "protocol",
    "write-batch", "read-batch", "only-write-batch", "outbuf", "address", "remote-option", "checksum-seed",
];
/// The short options that take a value, of rsync and of scp; the rest of a cluster after one is that value.
const RSYNC_SHORT_VALUES: &str = "BefMT@";
const SCP_SHORT_VALUES: &str = "cDFiJloPSX";

/// A call of `scp` or `rsync`: its options, each without its value, and its operands.
#[derive(Default)]
struct Call {
    options: Vec<String>,
    operands: Vec<String>,
}

fn read(program: &str, args: &str) -> Call {
    let rsync = program == "rsync";
    let short_values = if rsync {
        RSYNC_SHORT_VALUES
    } else {
        SCP_SHORT_VALUES
    };
    let (mut call, mut options_end) = (Call::default(), false);
    let mut it = words(args).into_iter().map(|w| w.plain);
    while let Some(word) = it.next() {
        if options_end || !word.starts_with('-') || word == "-" {
            call.operands.push(word);
            continue;
        }
        if word == "--" {
            options_end = true;
            continue;
        }
        let takes_value = match word.strip_prefix("--") {
            Some(long) => rsync && RSYNC_LONG_VALUES.contains(&long),
            None => word[1..]
                .char_indices()
                .find(|(_, c)| short_values.contains(*c))
                .is_some_and(|(i, c)| i + c.len_utf8() == word.len() - 1),
        };
        if takes_value {
            it.next();
        }
        call.options.push(word);
    }
    call
}

/// The host a call of `program` (`scp` or `rsync`) whose arguments start `args` copies to: its last operand, after a
/// source, is `[user@]host:path`, `host::module` or `rsync://host/...`.
pub(super) fn destination_host(program: &str, args: &str) -> Option<String> {
    match &read(program, args).operands[..] {
        [_, .., last] => host_of(last),
        _ => None,
    }
}

/// Whether the call removes files on the side it copies to: rsync's `--delete` and its kind, and `--del`.
pub(super) fn deletes_there(program: &str, args: &str) -> bool {
    read(program, args)
        .options
        .iter()
        .any(|o| o == "--del" || o.starts_with("--delete"))
}

fn host_of(operand: &str) -> Option<String> {
    let host = match operand.strip_prefix("rsync://") {
        Some(rest) => rest.split(['/', ':']).next()?,
        // A colon before any slash names a host.
        None => operand
            .split_once(':')
            .map(|(h, _)| h)
            .filter(|h| !h.contains('/'))?,
    };
    let host = host.rsplit_once('@').map_or(host, |(_, h)| h);
    (!host.is_empty()
        && host
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b)))
    .then(|| host.to_owned())
}
