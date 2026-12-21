"""A command for the lease tests whose process group outlives its first process, held from outside the group.

    python3 group.test-helper.py zombie|joiners <pids file>

The first process (the group leader) forks a keeper that moves to its own group, so a signal to the leader's group
never reaches it. The keeper parks a child in the leader's group that exits and is never reaped: an unreaped zombie
that keeps the group in being. It writes "<keeper pid> <zombie pid>" to the pids file.
  zombie   nothing else: once the leader exits, only the zombie is left.
  joiners  two chains also keep a running process in the group that ignores SIGTERM. Each holds the write end of a
           pipe that a standby outside the group reads; when the running one dies, even by SIGKILL, the pipe closes,
           the standby joins the group at once and arms a standby of its own. The chains stop after a minute.
The leader writes PID_FILE once the group is in that state and exits 0.
"""

import os
import signal
import subprocess
import sys
import time

mode, pids = sys.argv[1], sys.argv[2]
group = os.getpgrp()
deadline = time.time() + 60


def state(pid):
    out = subprocess.run(["ps", "-o", "stat=", "-o", "pgid=", "-p", str(pid)], capture_output=True, text=True).stdout.split()
    return (out[0], int(out[1])) if len(out) == 2 else (None, None)


def run_in_group(outside):
    """Run in the leader's group with a standby armed in the group `outside`, until killed or past the deadline."""
    signal.signal(signal.SIGTERM, signal.SIG_IGN)
    read_end, write_end = os.pipe()
    if os.fork() == 0:
        os.setpgid(0, outside)
        os.close(write_end)
        os.read(read_end, 1)  # returns once every process holding the write end is gone
        if time.time() < deadline:
            os.setpgid(0, group)
            run_in_group(outside)
        os._exit(0)
    os.close(read_end)
    time.sleep(max(0, deadline - time.time()))
    os._exit(0)


keeper = os.fork()
if keeper == 0:
    os.setpgid(0, 0)
    zombie = os.fork()
    if zombie == 0:
        os.setpgid(0, group)
        os._exit(0)
    if mode == "joiners":
        for _ in range(2):
            if os.fork() == 0:
                os.setpgid(0, group)
                run_in_group(os.getpgid(os.getppid()))
    with open(pids + ".tmp", "w") as f:
        f.write(f"{os.getpid()} {zombie}")
    os.rename(pids + ".tmp", pids)
    time.sleep(max(0, deadline - time.time()))
    os._exit(0)

while not os.path.exists(pids):
    time.sleep(0.02)
zombie = int(open(pids).read().split()[1])
while True:
    stat, pgrp = state(zombie)
    if stat is not None and stat.startswith("Z") and pgrp == group:
        break
    time.sleep(0.02)
if mode == "joiners":
    time.sleep(0.5)
with open(os.environ["PID_FILE"], "w") as f:
    f.write(str(os.getpid()))
