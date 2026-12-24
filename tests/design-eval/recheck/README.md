# Recheck a choice of model or tool

A design trial for lina#1243. When a model or work kit changes, it names the recommendations to test again and says whether
the new results justify another choice. It is no product feature.

**All results here are synthetic.** `alder`, `birch` and `cedar` are invented and no model ran. The grades were written by
hand to show how a decision is made. They rank no real model.

```sh
node --test "tests/design-eval/recheck/*.test.mjs"
cd tests/design-eval/recheck
node cli.mjs plan birch-2      # which comparisons the change calls for
node cli.mjs decide birch-2    # what the results allow, and the proposed choices
```

Both commands print JSON and write nothing. Applying a proposal to `choices.json` is a person's edit. Live routing belongs to
lina#166.

## Files

| Path | Holds |
| --- | --- |
| `set/set.json` | The tasks in the [grader's set format](../../../docs/core/grade.md#the-set). Its checks expect `set/` at `/set`. |
| `set/cases.json` | For each task: version, allowed kits, needed capabilities, passes, the small trial to run first, and digests of its input and its test. An edit that leaves the digests is refused. So is one that leaves the version, once a recorded run of that version is read. |
| `choices.json` | What is available now, the setups (model, kit, representation), and the current, alternative and dismissed setup of each case |
| `results/<batch>/change.json` | The change that started the recheck. It may set `version`, `available` and `capabilities` of items in the inventory. Any other name or field is refused, and so is a change that leaves an item as it is. |
| `results/<batch>/<n>.grades.json` | One blind pass, in the format `lina-core goals grade` writes: checks, review, routing, tokens and seconds, each in its own field |
| `results/<batch>/runs.json` | What the grades lack: the setup, `started_runtime` as lina#652 names it, the case version, and the hash of each delivered file |

The grader takes one run of each maker per task, so the current choice sits in the `reference` place and each candidate gets a
file of its own. The models that count are the `usage_model` of the last routing attempt of each part, with the version after `@`.

To add a model or kit, first put it in `choices.json` with `"available": false`, a setup that uses it, and that setup among the
alternatives of its cases. The change then sets `"available": true`.

## How it decides

1. **Affected.** A setup is affected when its model or kit changes version or availability, or gains or loses a capability the
   case needs. If the current choice is affected, every candidate of that case is compared again.
2. **What counts.** A run counts only with the present versions, input and test. A run counts for the model that was asked only
   if that model made the last attempt of every part. A run without recorded routing counts for no model.
   A pass with two runs of one setup on a case does not count, and neither does one where the candidate or the current choice has no run.
   Every run of such a pass is listed under `ignored` with its verdict. Read that list before you apply a `switch`: a failure
   of the candidate can be in it, and it does not change the outcome.
3. **Same tools.** Every field of `started_runtime` is compared, and `changed` lists those that differ. If anything but `kit`
   or `setup` differs between the two sides, the case is `unverified`, because the model may not be the cause. The kit is part
   of the choice. `setup` is a hash of the tool's name, repository, base, branch and kit, so it is shown and does not decide.
4. **Dismissed approaches** pass the case's small trial first, then the full comparison.
5. **Outcome.** A failed run is worth nothing, and a passed one is worth its blind grade. Tokens and seconds are never
   read for it. `decide` prints them for each counted run under `resources`.

| Outcome | When |
| --- | --- |
| `switch` | The candidate is better in every pass that counts, and enough do, or the current choice cannot run and the candidate passes |
| `keep` | The candidate is worse, equal or mixed, or a dismissed approach fails its trial again |
| `unverified` | A capability, a result or enough passes are missing, the tools differ, or two candidates both win. The current choice stays named. |

## Recorded changes

| Batch | Case | Outcome | Because |
| --- | --- | --- | --- |
| `birch-2`, a new version | `hours-final` | switch to `birch-script` | Improvement: 4 against 3 in both passes |
| | `sign-up-note`, `hours-trial` | keep | Inconclusive: equal grades |
| | `step-free-route` | unverified | `birch` cannot read pictures |
| `birch-fast`, a faster version | `hours-final` | keep | Regression: it passes the trial, then tells visitors the midday break is open |
| | `sign-up-note` | keep | Regression: Theo has to sign up after all |
| | `hours-trial` | keep | Inconclusive: equal grades |
| | `step-free-route` | unverified | `birch` cannot read pictures |
| `new-inputs`, new capabilities | `step-free-route` | switch to `alder-table` | The table of doors gives a route without steps. Another model on the same picture fails too. |
| `alder-gone`, a model withdrawn | `sign-up-note` | switch to `birch-note` | The remaining setup passes |
| | `hours-final` | unverified | `cedar` answered in place of `birch` |
| | `hours-trial`, `step-free-route` | unverified | No other setup can run |

## Quick look or deep check

These follow from the synthetic cases above. Check them against real runs before relying on them.

| Situation | Enough | Outcome behind it |
| --- | --- | --- |
| Is this possible at all? | One pass of the small trial | `hours-trial`: the one-line draft and the full version both pass, so the quick setup stays. |
| A short text that a person reads before use | One blind pass that lists each exception as its own item | `sign-up-note`: in `birch-fast` one pass was enough to see that Theo's exception was lost. |
| Rules with exceptions that people rely on | Checks of the edge cases and two passes | `hours-final`: the `birch` draft passes the trial and fails at Friday 23:30, and `birch-fast` fails at Wednesday 12:45. The trial shows neither. |
| Every model fails in the same place | Try another representation before another model | `step-free-route`: the picture fails with both models, and the table works with the first. |

## Limits

- Only the checks of `hours-*` and `step-free-route` run again in the tests. The blind grades are written, not measured.
- The grader has not read this `set.json` or written these grade files.
- Two passes with the same result can still be luck. The number of passes is set per case and is not a statistical test.
- Two passes may hold the same delivered file. Then they show two gradings of one result, not two runs. Both passes of
  `hours-final` in `birch-2` are like this, and so are both in `birch-fast`.
- `sign-up-note` and `step-free-route` need one pass, so two of the three recorded switches rest on a single one.
- A digest shows that a case changed. An edit that also sets the digest is caught by the recorded runs, not by `plan`, which
  reads none.
- A pass has to hold a check and a mark for each done-when item. Whether its checks are all those of the set is not compared.
- The reviewer has no version in `set.json`, and the grades do not name it. A new version under the same name goes unseen.
- A capability is compared by name. A misspelled one in a change reads as one that no case needs.
- If only `setup` differs, the hash does not tell whether the tool, the repository or the branch did.
- The tools are compared between the two sides of a pass, not between a small trial and its full comparison.
- A new version of the tool that runs the work (`engine`, `node` and so on) is no change you can plan for. It shows only in the
  runs. `plan` does not say when no setup uses the item that changed.
- Only the runs of the named batch are weighed. A failure of the candidate in an earlier batch does not change the outcome,
  even on the same versions. `since` shows how the earlier run ended (`verdict`) and what differs now (`changed`).
- `since` compares with the last earlier run in the order in which `choices.json` names the batches, not by date. It also
  lists every other earlier failure on the same versions, also when the `setup` hash differs. Older runs on other versions are not listed.
- A setup with recorded runs has to stay listed for its case, as an alternative or as dismissed. Otherwise its batches are refused.
- A change that only reorders or repeats capabilities is accepted, and `plan` then names no case.
- The blindness check finds only the names of setups, models and kits in a review.
