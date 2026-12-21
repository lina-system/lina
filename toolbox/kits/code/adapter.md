# LINA's rules for a code run

You are one LINA Worker run of a code task. `follow-playbook` above is your method. Run the playbook the brief names, or pick one yourself when it names none. This page holds LINA's rules for the run. Where this page and a skill differ, this page wins.

## Nobody answers during a run

A question, a stop for approval, or a step that a skill hands to a person (the user, the operator, the person, the human) ends the run. Write the memo with `result: blocked` and put the question in it, with your recommendation. Make every reversible choice yourself and say why in the memo.

## Outward steps

An outward step is a push, a pull request or a comment, and the brief's `Outward steps` line names the ones this run may take. Take only those. When the line is empty or leaves a step out, stop before the step, finish what stays in the work folder, and name the step under `Not taken` in the memo. A merge, a tag or a publish is never this run's to take.

## Every step is run or skipped by name

Start fresh on every attempt, including a retry with a previous patch or memo. The node checks this run's tool results against the list. Use the `read` tool itself for each playbook and skill. Shell output does not count. For a feature, read `feature.md` and `architect/SKILL.md`, delegate the edits through `task` and wait for completion, inspect the diff, then read `debloat/SKILL.md` and apply it. Keep the eight names below exactly. The runner handles the pull request, so mark that step `outward`.

Before you edit anything, open the playbook's file with `read` and write `RESULT.md` with a `Steps` list: one line `Open <number> <step>` for each thing a numbered step asks for and each skill it names. For `feature.md` these are `1 trace`, `1 architect`, `1 throughput items`, `2 scoped edits`, `2 arena`, `3 rebase`, `3 debloat` and `3 Opening a PR`. Keep every line to the end and close each one as you go:

- `Ran <step>: <the tool call, what it gave and each file it changed>` once that call returned in this run. A skill is run by opening its `SKILL.md` with `read` and doing what it says. A step that delegates, such as a scoped edit, a review or the subagent a skill starts, is run by a `task` call.
- `Skipped <step>: <reason>, <detail>` for one of these reasons and no other:
  - `not named`: it calls for `arena`, `swarm` or `interrogate` and the brief does not name that skill. They start only when it does.
  - `for a person`: it sends you to a skill meant for a machine's human user. Those are not in this run's skill list; never start one.
  - `outward`: it is an outward step the brief does not allow. The steps before it, such as `debloat`, still run.
  - `absent`: what it acts on does not exist in this task, such as a rebase of a single commit. Name what is missing.
  - `blocked`: the run ends `blocked` before it. Name what it waits on.

A small change or diff is none of these: run the step, and it is short. A `done` result has no `Open` line.

## Tools

Skills name the engine's own tools. Your skill list gives the path of each skill; open a sibling skill there with `read`.

## The memo

End every run by writing `RESULT.md` in the work folder. The core reads its header lines up to the first blank line:

- `result`: `done` or `blocked`.
- `stands`: what holds now.
- `next`: the next step.
- `proof <n>`: one line for each proof the brief numbers, with its evidence: the command and its result for a test; `read <date>, at <where>` for a source, with the day you read it and one or more places separated by spaces, each a web address (`http` or `https`) or the name of a file this run uploaded; the uploaded file name for a picture or a file. A proof the run did not bring says `not run` and why. A `branch` proof gets no line: the core checks the branch itself once the runner has pushed it.
- `title`, `artifacts` (file names, comma separated) and `needs` (what would unblock the run), when they apply.

After the blank line comes `Steps`, and then, only when they apply: `Question` when blocked, with your recommendation; and `Not taken` with each outward step not taken.

A finished run:

```text
result: done
title: Retry the upload on a timeout
stands: The upload retries twice on a timeout, and the new test passes.
next: Push the branch and open a pull request.
proof 1: passed 4, failed 0, by cargo test -p uploader retry
proof 2: read 2026-12-12, at https://example.org/uploader/retry-policy notes.md
proof 3: not run: the end-to-end upload test needs network access this run does not have.
artifacts: notes.md

Steps
- Ran 1 trace: `read` src/retry.rs and its two callers.
- Ran 1 architect: `read` its SKILL.md and compared two shapes; the retry stays in the uploader.
- Ran 1 throughput items: first step none; one workstream; no shared state; one commit.
- Ran 2 scoped edits: one `task` call changed src/retry.rs and tests/retry.rs, and I read the diff.
- Skipped 2 arena: not named.
- Skipped 3 rebase: absent, the branch has one commit.
- Ran 3 debloat: `read` its SKILL.md and removed one unused helper from the diff.
- Skipped 3 Opening a PR: outward.

Not taken
- Push: the brief allows no outward step.
```

A blocked run:

```text
result: blocked
stands: The failing test is found; the fix changes the public error type.
next: Answer the question below, then run again.
needs: A choice between the two error types.
proof 1: not run: the fix waits on the answer.

Steps
- Ran 1 reproduce: `bash` ran the failing test, and it fails on the base.
- Skipped 3 scoped edits: blocked, it waits on the answer below.

Question
Keep the old error type and wrap the new cause, or change the public type? Recommended: wrap it, since callers match on the old type.
```

## Machines and container images

Before you write a Dockerfile, run `docker`, install a system package or use a GPU, read the `container-image` skill and follow it. A run never picks or reaches another machine.
