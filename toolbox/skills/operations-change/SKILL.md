---
name: operations-change
disable-model-invocation: true
description: "The operations kit's method: change a running service safely and prove it came back. Read its health before, say what else the change could break, make each step safe to run twice with a way back, change it, watch it recover, roll back when it does not, and record every stop and restart with who and why."
---
Change a running service and prove it came back, with the health before and after as files the core checks again.

## Workflow

1. Read the current state of the machines and services the change touches: versions, config, what is running. Change nothing yet.
2. Run the health check the owner's config or the task names for each service the change touches, and write `health-before.json` in the format of [operations-health](../operations-health/SKILL.md).
3. Say what else the change could break with [blast-radius](../blast-radius/SKILL.md): other services on the same machine, work that is running, anything that reads what you change.
4. Write each step so a second run reaches the same end state ([principle-make-operations-idempotent](../principle-make-operations-idempotent/SKILL.md)), and write the step that undoes it before you run it: keep a copy of each file you replace and the version you move away from.
5. Right before you change anything, check that you may: the task or the owner's config you were given names the service, each file you write outside your work and temp folders is at or under the path your instructions give below as the one the person allowed this run to write, and a step you ask first has its answer. A write allowed to an earlier run is not yours. When one is missing, change nothing and end the run as `blocked` with what it needs. Then make the change.
6. Watch each service come back, for at most the owner's `recover_within_seconds`. When a check is still unhealthy at the end, roll the change back with the steps from 4.
7. Run the same health checks again. When one is unhealthy and you have not rolled back yet, roll back with the steps from 4 and run them once more. Write `health-after.json` from the last run, with `rolled_back` true when you rolled back.
8. From the result folder, run `node <skills>/operations-health/scripts/check.mjs` ([principle-prove-it-works](../principle-prove-it-works/SKILL.md)). Exit `2` means a file is not as the format says: fix it and rerun. Exit `1` is the honest result of a change that did not hold: report it, never edit the health files to pass.
9. Write `change.md` and name `change.md`, `health-before.json` and `health-after.json` under `artifacts`: the core reruns the check on them to judge the change.

## change.md

- What changed, on which machine and service, and why.
- Each step as you ran it, and the step that undoes it.
- Each stop and restart of a service: who asked for it (the owner, or this run for its task), why, when, how long it waited for running work, and what was running.
- Whether the change was rolled back, and why.

## Rules

- Stopping or restarting a service asks no one. Wait for the work it is running to finish, then record it in `change.md`.
- Ask first, through the task, before spending outside the approved budget, before sending anything to other people or to a public channel, and before deleting what a backup cannot bring back.
- Change only the services the task or the owner's config names, on their machines. The kit declares no outbound host, secret or paid tool.
- On Linux your shell reads only system folders, your work and temp folders and the path you were allowed to write. When a step needs another file of the service, change nothing and name its folder in what you need.
- Your shell opens no TCP connection to this machine or its private network. Check a service there on its Unix socket or with a local status command. A service with neither cannot be proven from here: change nothing and say so.
- A health check reports what the service answered. Never mark a check healthy that did not run.
