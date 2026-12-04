# `terminal`

`terminal` runs one shell command with `bash -c` on the machine the core runs on, which is none of the work machines.
The host is Linux or macOS, and the command runs in the foreground.
It is for short work, reading above all; anything meant to outlive the turn, or to change the machine, is handed to a
goal (`goal_open`) and its run.
The first command of a conversation starts in the agent's `workdir`, or in the home folder when the agent has none.
The folder the shell ends in and its exported variables carry to the next command of the same conversation, also
after an `exit` in the command; a command that is ended, or that `exec` replaces the shell, carries nothing. If the
saved folder is gone, the next command starts in the start folder again. The core keeps this in memory, so a restart
forgets it.

Before a command runs, the guards read it. A command that could do damage is shown to the person in the app, as an
approval request with the command and the reason, and runs only once they approve it; a rejected command never runs,
and the model reads that the person rejected it. A refused command never runs, whatever the person says, and the
model reads why. A command may touch anything, so it never runs beside another call of the same reply, and a stop
after it started records that its outcome is unknown.

A command runs in its own process group, with no input. Its output and its error output reach the model as one text.
A command still running at the round's limit (see [The tool round](../tools.md#the-tool-round)), or when the turn is
stopped, is ended with its whole group: SIGTERM, then SIGKILL after one second. A process it started that left the
group, with `setsid` for example, is found before the first signal and killed too. The result of a command the limit
ended has the output so far and an error that says it timed out and hands long work on: a conversation session to the
goal session, a goal session to a worker. A command that finishes ends with its group as well: a process it left in
the background gets SIGTERM, and SIGKILL when the group has not emptied after one second. The result comes once the
group ended.

The core's shutdown (SIGTERM or SIGINT) ends the group of every command still running the same way before the core
exits. On Linux the shell also asks before it starts to be killed when the core dies, so a crash leaves no shell
behind; what the shell started is still running, and on macOS the shell is too. The next start ends the process
group recorded for each terminal command that crash left staged, and leaves a process id that now belongs to a
different process alone.

The shell writes only to the conversation's scratch folder, `scratch/<conversation>` in the LINA home, which is also
its `TMPDIR`. The core removes the folder 30 days after the last write in it. On Linux with Landlock the operating system holds it there: the rules are set in the shell before it
starts and hold for everything it runs. It reads and runs as before, it may write to `/dev/null`, and any other write
is refused. When the output then shows a refused write (`Permission denied`), the result carries the error
`This terminal writes only in its scratch folder ($TMPDIR): this needs a run, hand it to a goal.` Where Landlock is not
available (macOS, an older Linux kernel), the guards stand in: a command whose text writes outside the scratch folder
(an output redirection, or `cp`, `mv`, `rm`, `mkdir`, `tee` and their kind on a path elsewhere, with a relative path
counted as elsewhere), commits or checks out with git, builds or installs is shown to the person first, with that
line as the reason.

The result has the output and the exit code; a signal that ended the shell counts as 128 plus its number. For a
non-zero code, `exit_code_meaning` says what it usually means when that is known, such as no matches for `grep`. An
output over 50,000 bytes keeps its first 20,000 and its last 30,000, with a notice of how many bytes were left out
between them; the values of the call's `secrets` are masked before that cut (below). Terminal escapes are removed and
secrets are masked by pattern before the model reads the output.

The command's environment is the core's own without the credentials of the core (`LINA_APP_TOKEN`,
`LINA_LARGE_FILES_KEY_ID`, `LINA_LARGE_FILES_SECRET`, `LINA_SECRETS_TOKEN`, `LINA_STORE_DSN`, `LINA_STORE_OWNER_DSN`,
`MAGPIE_API_KEY`), of the secrets backend (`OP_CONNECT_HOST`, `OP_CONNECT_TOKEN`, `OP_SERVICE_ACCOUNT_TOKEN`), of
model providers, tools and gateways, and without the
supervisor's `NOTIFY_SOCKET`, `WATCHDOG_PID` and `WATCHDOG_USEC`. Its `PATH` keeps its own entries and gains the usual
tool folders it lacks, then `~/.local/bin`. The core finds `bash` on that `PATH` once, so a command that exports a
`PATH` without bash does not stop the next command from starting.

A call may name items of the install's vault in `secrets`, beside `command`: a list of entries
`{"item": "<title>", "field": "<label>", "env": "SERVICE_TOKEN"}`, with `env` in capital letters, digits and `_`. The
core reads each entry from the vault, writes one row of the record of secret uses for each, with the call's id, before
any value is handed over ([work.md](../work.md#the-record-of-secret-uses)), sets the variables on that one command's
shell, and runs it. The agent asks nobody. An entry that cannot be read is the tool's error, and the command does not
run: secrets are off, the backend fails, no item has the title or two have it, the item has no field of the label,
or the value is shorter than 8 characters ([Failure](../../design/secrets.md#failure)). A failure of the backend
carries the backend's own line, or the core's when `op` wrote none. A value that short cannot be told apart from
ordinary text, so an item whose value is a PIN or a short code cannot be used. An install started with
`--secrets <vault>` and `LINA_SECRETS_TOKEN` reads through the `op` backend ([secrets.md](../secrets.md)), and tests
use the stand-in.

The output is masked for the exact values, each becoming `«redacted-secret»`, before it is cut to its head and tail,
so a cut cannot leave half a value. The mask is `exact` in `crates/lina-core/src/redact.rs`, with `Exact` for output
that arrives in pieces, and the MCP servers' credentials use the same one. The variables do not carry: the shell's
saved state drops each declared name, and any exported variable whose value holds one of the values. The
`secret_upload` guard leaves out the names the call's own entries declare, so a sign-in by a form runs without an
approval; a credential file, or a secret-looking variable the call did not declare, still asks, and every other guard
reads the command as before. A command written to change the value's form before it prints it, or to copy it to a
file, gets around the mask ([the design](../../design/secrets.md#a-conversation)).

These parts of the Python terminal are not carried: the login shell and the sourcing of rc files, the per-call
`timeout`, `workdir`, `background` and `pty` parameters, background processes, sudo, remote and container
environments, the `_HERMES_FORCE_` unwrap (such names are dropped), the virtual environment markers, the `PAGER`
defaults, the profile and gateway machinery, and the snapshot file.
