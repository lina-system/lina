# LINA's work-instruction skills

This folder is the one set of work instructions that LINA owns. Every agent of LINA and every coding tool in a
run reads its instructions from here, at one version. The set is made from all of paperthin 1.0.0 and all of
pstack. [TABLE.md](TABLE.md) has one row for every skill, playbook and principle of both sources and says where each
went, and why.

| Path | What it holds |
|---|---|
| [`base/`](base/) | The core's base text and the rules for how an agent talks to the person. |
| `skills/<name>/` | One skill: a `SKILL.md`, and the scripts and references it uses. The folders are flat, so a link `../<name>/SKILL.md` reaches another skill. |
| `skills/poteto-mode/playbooks/` | The playbooks. `poteto-mode` routes a task to one of them. |
| [`TABLE.md`](TABLE.md) | Where every skill, playbook, principle, rule and check of the two sources went, the names that changed, and the contradictions that were settled. |

## Roles

- **The person** is the one human LINA works for. A skill text that says "the person" means this human.
- **An agent** is an agent of LINA in a conversation with the person. Agents differ only by field and voice.
- **A goal session** is an agent's session that drives one goal. It plans the tasks, writes the brief of each run
  and reads each run's memo.
- **A run** is one coding tool that works one task from its brief on a work machine, in the task's folder. The
  skills that the brief names are in that folder.

## Who may start a skill

The table's column "Started by" has one of three values for each skill.

| Value | Who starts the skill | Which skills |
|---|---|---|
| `any` | An agent, a goal session or a run starts it when its description fits the situation. | The skills that the model may invoke in paperthin, and the two merged skills. |
| `named` | It starts when the person asks for it, or when a goal session's brief names it. | The skills, principles and playbooks of pstack. |
| `person` | It starts only when the person asks for it. A brief names it only when the person asked, and says so. | The skills that only the user may invoke in paperthin. Each gives its reason in its own text. |

A skill that has started may open the skills that its own steps name. `poteto-mode` opens a playbook and the
principles it applies in this way. The frontmatter line `disable-model-invocation: true` is kept from the source
and marks every skill that is not `any`.

## How a skill reads in LINA

These rules hold for every skill of the set. A skill text that depends on one of them was left unchanged.

- **The base text stands above every skill.** Where a step of a skill and a rule of
  [the base text](base/how-lina-works.md) disagree, the rule of the base text holds. A skill is LINA's own
  instruction: an agent follows a skill that it started, below section 2 of the base text and below what the
  person says.
- **A question.** In a conversation a question to the person is the `clarify` tool. In a run a question, a stop
  for approval, or a step that the text hands to the person ends the run with `result: blocked` and the question
  in its memo. The goal session carries the question to the person.
- **An outward step in a run.** A run pushes, opens a pull request, merges, tags, publishes or comments only when
  its brief says so. Otherwise the run ends and names the step in its memo.
- **A subagent.** "Start a subagent" means the coding tool's own subagent in a run. In a conversation it means a
  plain subagent run that the core starts. A reviewer, a verifier or a judge inside a skill is such a subagent or
  a separate run. Its finding is data for the one that asked. The core alone judges whether a run succeeded.
- **The tool and the tier.** The core sets the coding tool and the tier of each run. A skill that wants a second
  opinion from another tool gets it as a separate run, which the goal session starts.
- **Another skill.** A skill reaches another skill by its name. In a conversation the agent opens it with
  `skill_view`. In a run the coding tool opens the skill in the task's folder. Where a paperthin text says a
  skill is "installed" or "not installed", read "in the set that is here". A missing skill is handled as that
  text says: the step is done by hand or reported as not run.
- **A step that cannot run.** When a step needs something that is not there, write one line,
  `Skipped: <step>. <reason>.`, and go on to the next step.
- **A tool name.** In a run `clarify` means the end of the run with the question, `checklist` means the coding
  tool's own task list, and `skill_view` means opening the skill's file.
- **Writing rules by scope.** `unslop` and `technical-writing` govern the prose that an agent writes. `re0`,
  `debloat`, `dedash` and `dedot` edit a text that exists and keep its voice.
- **Scripts.** The scripts of a paperthin skill need Node. The scripts of a pstack skill need Node or bun, as each
  script says. A skill's tests sit beside its scripts and are run by hand. A script is the source's file, except
  where [TABLE.md](TABLE.md#scripts-that-differ-from-the-source) records a change.
- **The target is not the set.** A skill that works on a repository's release, install text or list of skills
  means the files of that repository. The set itself has no installer, no update job and no release.

## Changing the set

These rules hold for every change to a skill of the set. A change to a skill updates its row of [TABLE.md](TABLE.md) in the same change.

### Principles

- **Trust the artifact, not the author.** A skill makes work read true to someone who wasn't there: *clear* (does it read?) and *correct* (is what it claims real?). The maker's in-session mind judges either worst, so a skill re-derives the work from what is true now or imports outside eyes.
- **Generic examples, not instances.** In a durable doc (a `SKILL.md`, its references, this README) an example stays generic (`(#123, @handle)`, `land/pr-<n>`); a real PR number, handle, SHA or range ages into residue a later reader takes for current fact.
- **One source of truth, and skills that complement one another.** One fact, and one mechanism, lives in one place, and everything else references it: a skill reuses what a sibling already does and rebuilds it only when it does not fit the work. Overlap between skills that do different jobs stays; each covers what the others leave. A skill still runs alone (a run has only the skills its brief names), so it never points at this README for a rule it needs while running, and [Conventions](#conventions) sets how it uses a sibling that may be missing. The one-home rule bends in exactly one place: a rule several skills need at runtime that no model-invoked sibling owns, which each carries inline and Conventions maps. Never dedupe them.
- **Restraint.** Change only what improves; a pass that finds nothing to improve changes nothing. The enemy is slop (noise, duplication, padding), not addition.
- **Edit as v0.** A change to a skill or doc rewrites the passage it touches as if it had always said so: a new idea takes its own step or sentence, and a neighboring sentence keeps its wording rather than carrying an appended clause. `re0` the edited passage before `sip`.
- **Recursive.** Every skill is general enough to use while building the skills, so the set is maintained with its own skills and each pass is audited and refined by the skills it holds.

### SKILL.md format

A skill from paperthin keeps this anatomy. A skill, principle or playbook from pstack keeps the shape of its source.

```
---
name: <kebab-name>            # matches the directory
description: "<trigger-rich one-liner>"
# disable-model-invocation: true   ← every skill not started by `any`
---

<one line: what the skill does>

## Goal
## Workflow      (numbered steps)
## Rules         (constraints)
## Verification  (checks before finishing; report what changed)
```

The frontmatter parses as YAML 1.1 and 1.2, so quote every description, and `name` matches the directory.

A Node script under a skill's `scripts/` runs from wherever its skill is linked (a symlink or a junction), while Node loads a module from its real path, so an entry check compares `realpathSync(process.argv[1])` with the real path of `import.meta.url`; compared as typed, a call through the link exits 0 having done nothing. Its tests call the CLI through a junction or symlink to the skill folder.

### Conventions

A skill names another in one of two ways, and only one of them is a dependency. A **call** is a step in the skill's own procedure that runs another skill or needs its result, written as a `skill_view` call. A **reference** names another skill for the reader (a router's candidate, a paired skill, the owner of a neighboring job) and depends on nothing. A skill calls a sibling where the sibling already does the work it needs, and a call that brings nothing the skill could not do as well alone is cut. Calls never form a cycle: if A's procedure calls B, or one of its steps needs B's result without a `skill_view` call, no chain of such dependencies leads from B back to A, directly or through other skills; a reference adds no link to that chain. A `skill_view` call however the sentence phrases it, a sibling named in backticks or quotes in a `## Workflow` step, or one named bare right after a call verb (run, call, invoke, hand to, pass to) is a call, so a boundary mention such as "do not call X here" belongs under `## Rules`. The calls and references in force:

- **orchestrator**: `sip` runs the set's clean-and-true checks. `backprop` carries a lesson back into its sources through `re0-memo`, `elon`, `ssotize`, `re0`, `debloat` and `re0-order`, in that order, and hands `dedash` and `dedot` to the person. `re0-loop` and `nba` run and navigate the coil cycle. `re0-workflow` picks, orders, shows and runs the skills for one stated intent, stopping at the first step a human must take; the user-invoked `paperthin` only forwards a request to it unchanged and stops when it is missing, and `re0-workflow` never routes back to it. `re0-release` runs the shipping and releasing checklist, runs `sip` when present and applies commit-economy directly; it never calls user-invoked `re0-git`, and tells the person to run it when an existing commit needs cleanup. `re0-plan` opens the iteration folder `re0-release` later retires: the one pairing between two user-invoked skills, and the one skill that assumes the whole set present instead of degrading. `re0-merge` walks reviewing and landing a contribution, using `shower` when present and handing each message to the person for `re0-git`. `ssotize-local` runs `ssotize`'s audit and approval first and adds only the filesystem identity work; unlike the others it stops when that skill is missing, since a link made without the audit skips the gate that makes it safe. An orchestrator degrades gracefully: it uses the model-invoked skills present, skips the rest, and hands a user-invoked step to the person.
- **single calls**: `debloat` calls `shower` to cold-read a cut, and `re0-memo` calls `detool` to strip names from a lesson, `crossthink` when every drafted prescription takes one route, `elon` to question the prescriptions and `scopechk` to place each lesson, carrying inline the larger-scale re-read of user-invoked `macrothink` and the first nail of user-invoked `hate`; each checks by itself when the callee is missing. `re0-readme` calls `ssotize` for a fact copied past the one-form-per-reader split, `detool` for stack nouns in the README, `re0-order` and `debloat` on the agent guide, and `sip` before its approval stop, reporting any step it could not run. `re0-import` calls `scopechk` before placing a whole item, `ssotize` on a subject already scattered, `factchk` when the person wants a claim checked, and `re0` on an owner that drifted. `re0-plan` calls `readback` to confirm a full design read and hands an active cycle to `re0-loop`, and `re0-squash` calls `readback` on the repository and the accepted losses before its delete.
- **paired skills**: deliberate mirrors or complements, a catalog fact rather than a runtime dependency (neither names the other, and each runs alone): `aim`↔`nba` run the same shape from opposite ends (intent from a handover, next action from live state); `macrothink`↔`multithink` are the fan-out and fan-in of a plural read, so a human can hand `macrothink`'s verbatim reads to `multithink`; `catchup`↔`nba` are the coil re-entry pair (orient, then act).

A rule several skills need at runtime, with no model-invoked skill that owns it to call, is carried inline in each. They are mapped here so whoever touches one copy keeps the others coherent; no skill reads this map at runtime:

- **edit-safety**: safe mutation (assert the target exists and report a MISS, edit unicode-safe, replace positional targets per occurrence rather than by blanket sweep, script large structural moves), in `re0`, `detool`, `debloat`, `re0-order`, `dedash`, `ssotize`, `re0-readme`, `re0-import`, `re0-style`.
- **negatives-as-corpus**: "cut" means move-to-archive, never delete; pruned and failed branches are assets, in `autobahn`, `re0-merge`, `re0-plan`, `re0-loop`, `re0-memo`, `re0-work`, `re0-release`.
- **bump by kind**: a version moves by the kind of change (a fix is patch, a new capability is minor, a removal with no replacement is major), never by its size, carried inline in `re0-release`'s bump step and `re0-plan`'s provisional version.
- **commit-economy**: the commit-message standard, stated in full by its home `re0-git` and carried inline in `re0-release`.
- **tell-family order**: the passes that remove machine-writing tells each state their class and this order inline, punctuation last because a rewrite regenerates dashes: `re0` (shape, by rewriting; an unsourced claim is observed, never deleted or sourced), `debloat` (excess, handing drift, duplication, dashes and stack nouns to their owners), `dedash` (punctuation, last), `dedot` (a second punctuation pass for the Korean middle dot, also after any rewrite); `detool` states that it is outside the family and `modelchk` that routing is not its dial.

Every inline rule copy and orchestrator edge stays coherent with this map: touch one copy, check the others. When a skill is added, renamed, removed, or changes who may start it, re-read every skill and doc that names it and update each one; an orchestrator that still calls a skill gone user-invoked, or routes to one that no longer exists, is a map that lies.

## Sources and licences

| Source | Version | Licence | Copyright |
|---|---|---|---|
| paperthin 1.0.0 | commit `1306ea4a2c038b5dee508db23197b3a19ccfbdfc` of `LilMGenius/paperthin` | MIT | Copyright (c) 2026 LilMGenius |
| pstack 0.15.50 | commit `eb55343ae3a4756eb49fee9367d1e870992414b4` of `cursor/plugins`, folder `pstack` | MIT | Copyright (c) 2026 Lauren Tan |

[NOTICES.md](NOTICES.md) holds the MIT notice of each source in full, as `LICENSES/Paperthin-MIT.txt` and
`LICENSES/pstack-MIT.txt` do for the repository. The unchanged copy of each source is in `paperthin/upstream/` and
`pstack/upstream/`. Its source record, [`paperthin/UPSTREAM.md`](../paperthin/UPSTREAM.md) and [`pstack/UPSTREAM.md`](../pstack/UPSTREAM.md), names the pinned commit and
the SHA-256 of every file of the copy.

A new version of a source comes in only by choice, as a new pinned commit. Nothing updates itself. Each changed
line of the new copy is read against the row of its skill in [TABLE.md](TABLE.md). A change to a kept skill is
taken over. A change to a changed or merged skill is taken over where the row's reason allows it. A change to a
dropped skill changes nothing.
