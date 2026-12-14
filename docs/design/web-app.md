# Web app design and M4 review

> Architecture: [Client-core UX contract](../ARCHITECTURE.md#client-core-ux-contract)

## Invariant

Start UI changes in the [canonical prototype](prototype/README.md) under `docs/design/prototype/`. Update the affected [captures](prototype/shots/) and pass [check-canon.mjs](prototype/check-canon.mjs) before porting a screen to `app/src/`. A person can follow a reference, act on it and return to the same item, reading position and draft.

### Forcing failure

The [screen review](https://github.com/lina-system/lina/issues/887) found competing ways to move an item into a conversation. Earlier screens offered 25 conversation buttons across the comparison set and up to five controls in a row. The previous sidebar specification also put Desk below conversations. Revision 3 puts Desk directly under Timeline and uses Share for ordinary items. Only a scenario detail offers **대화로 시작**.

## One item in the center

Use **Tasks -> Conversations -> My Environment -> Me** on desktop and in the phone menu. The [desktop sidebar](prototype/shots/pc-sidebar-desk.png) is 248 px wide. The [phone menu](prototype/shots/phone-menu-desk.png) follows the same order. [nav-order.ts](../../app/src/ui/canon/nav-order.ts) exposes both menus.

| Section | Full design | M4 release menu |
|---|---|---|
| Tasks | Search, To-dos, Scenarios, Feed, Timeline, Desk | Search, To-dos, Desk, Feed |
| Conversations | Agent name and preview, with the active selection visible even in short windows | Same |
| My Environment | Settings and Nodes in one compact row | Same |
| Me | Current user's portrait and name at the foot of the sidebar | Same |

Open detail on request, a direct link or a restored selection. Keep the bell and device controls reachable. Keep the [work-only build](../../app/README.md#work-only-install) limited to its existing destinations.

### Screens and release boundaries

| Surface | Interaction contract |
|---|---|
| Talk and goals | Preserve the [chat column and composer](chat.md). Keep drafts with their intended agent or goal. Show the plan, verified progress and result. Acknowledging a request proves receipt only. |
| To-dos | Add a row, expand the pending choice and decide in place. Group ongoing agent work below. Open the original task, question or goal. Only the [approval card](cards.md) can settle a protected action. |
| Desk C | Keep pins, file table and version inspector together. Compare versions and restore as a new version. Reopening an item from a conversation or goal preserves identity, data and access checks. Render documents as text, CSV as tables and PDFs from their actual pages. |
| M4 Feed A | Show the source, time and reason for a [personal recommendation](https://github.com/lina-system/lina/issues/807). Scroll the [list and article](prototype/shots/pc-feed.png) independently. On phones push the [article](prototype/shots/phone-feed-article.png) over the [list](prototype/shots/phone-feed-list.png). Keep notes and underlines when returning. Use only photos belonging to the article. |
| Later Scenarios | Open the same [catalog](prototype/shots/pc-scenarios.png) from the task tab or chat. The [detail](prototype/shots/pc-scenario-detail.png) shows example output, inputs, steps, a recommended agent and why. Choose an agent to start in a conversation. Reopen it from run history. |
| Later Studio | Start [personal authoring](https://github.com/lina-system/lina/issues/897) with a sentence or a copy. [Mode A](prototype/shots/pc-studio-a.png) appends each answer, highlights changed steps and keeps the run condition separate. Modes B and C compare layouts. Keep text areas fixed in width and height during editing. Testing, saving a personal copy and requesting review are distinct actions. |
| M6 Timeline | Present [World](https://github.com/lina-system/lina/issues/338) as a continuous stream of posts, quoted posts and replies on [desktop](prototype/shots/pc-timeline.png) and [phone](prototype/shots/phone-timeline.png). Follow a quote to the source. Keep this stream separate from personal Feed. |
| Settings and Nodes | Show scope and effective state. Return to the referring task. Connecting an account grants no approval for another action. |

The prototype uses local fixtures. The M4 switch changes navigation only. Port screens against available APIs and keep unsupported actions out of release builds. Never fill a missing service response with a prototype answer.

### Share, comments and references

[ItemActions, ShareSheet and ReferenceCard](../../app/src/ui/canon/item-actions.tsx) share [styles](../../app/src/ui/canon/canon.css). Use at most four controls per item row in this order. Reply opens the item's thread, React changes the reaction, Share opens destinations and More holds secondary actions. Version selectors choose a revision and do not count as actions.

- A comment stays on its item. An `@` mention invites the named agent into that thread. Keep private conversation drafts separate.
- Open the [desktop popover](prototype/shots/pc-feed-share.png) by the Share button or the [phone sheet](prototype/shots/phone-share-sheet.png) at the bottom. Show a one-line title and source preview above agent faces in recent conversation order. Copy link, Save to Desk and Add to To-dos use the same item address. Cancel, Escape or an outside click dismisses without sending.
- Selecting an agent adds a [reference card](prototype/shots/pc-talk-ref.png) with source, title, first line and optional thumbnail. Keep the displayed excerpt separate from the return address. Opening the card rechecks access and restores the reading position with a brief highlight.

### Resize and return

At 900 CSS px or less, use the [phone stack](../../app/src/ui/canon/phone-stack.ts). Menu, list, detail and replies each push from the right over 260 ms. Only the share sheet rises from below. Back pops one visit. Save horizontal and vertical scroll offsets per region and visit. Restore them after mounting the destination. Keep focus with the original control and preserve the draft when a message arrives.

A rightward drag starting within 32 px of the left edge reveals the previous page from a 30% left offset. Commit at 40% of the width or a release speed above 0.45 px/ms. At 390 px a slow drag commits at 156 px. Cancel vertical gestures and short, slow drags. Respect reduced motion. Preserve [browser history](../../app/.agents/skills/verify-lina-app/features/phone-nav.md) and [chat sidebar behavior](../../app/.agents/skills/verify-lina-app/features/sidebar.md) across resizes.

## Shared design tokens

### App adoption

Edit [tokens.json](tokens.json) for shared values. Run `npm run tokens` in `app/`. The [generator](../../app/scripts/design-tokens.mjs) maps JSON roles into the [app stylesheet](../../app/src/design/tokens.css) and writes an identical [prototype stylesheet](prototype/tokens.css). The prototype uses `layoutTrial.nav-width` through `--nav-width`. Existing app screens retain their current widths until each screen moves. The app stylesheet owns dark colors and the Korean font stack.

Keep 15 px desktop and 17 px phone reading sizes, 44 px touch targets and visible keyboard focus. Use `--separator` for decoration, `--field-line` for field edges and `--ring` for focus. The app keeps `--label-2` because `light.muted` on a sidebar chip reaches only 4.31:1. Use text shades for red and orange state words. Pair color with a visible mark and accessible state. Keep [literal exceptions](../../app/src/design/value-exceptions.json) specific to a file, value, count and reason.

## Proof

Run the following in `app/` with dependencies installed.

```sh
npm run check:design
npm run typecheck
npm run check:personal
npx vitest run src/ui/canon/canon.test.tsx --maxWorkers=2
```

The design check compares generated values and both stylesheets, checks app color and font use and renders both prototype layouts. Count each base route once per layout. Allow no conversation buttons on lists, at most one per detail and at most five in total. The checker also exercises overlays, preview types, PDF and page hashes, photo reuse, prohibited phrases, mentions, Studio edits and swipe thresholds. The required Lint job runs the token and prototype checks even for a documentation-only pull request.

For each screen port, compare the canonical and running app captures side by side at 1280 and 390 CSS px. Verify the same action and return path on real client data before release.

### State follows evidence

| State | What the person sees and can do |
|---|---|
| Input | Keep the current draft, its destination, and any field error next to the affected value. Cancel without sending. |
| Loading | One progress indicator while the request is outstanding. Keep the last good result visible on refresh and show its age. |
| Empty | A successful response with no matches offers a change of filter or a valid first action. |
| Access denied | On a denial or revocation, remove protected content and stop the action. Offer only a permitted way to restore access. |
| Disconnected or stale | Keep a local draft. Show the last confirmed state. If another window changed the record, compare versions before writing. |
| Stopped or partly complete | Identify the saved work and the unfinished step. Resume only what remains. |
| Error or retry | Preserve valid input on failure. If a send may have succeeded, reconcile the original request before retrying. Never redirect it to another goal. |
| Complete | Show verified task counts, a saved revision, or a confirmed service result. An acknowledgement or an external handoff proves only that step. |

Use the [app's state words](../../app/.agents/skills/verify-lina-app/features/README.md#screen-state-words). Label controls by their effects. Avoid decorative badges and extra instructions that compensate for an ambiguous control.

## M4 exit review

The [M4 exit review](https://github.com/lina-system/lina/issues/893) requires the [M2 through M4 web journeys](https://github.com/lina-system/lina/issues/1) on the same candidate. Compare a clean install with a direct upgrade from `v0.0.1-alpha.1.1`. Cover the features committed to those milestones and the entry points present in the build. Record missing required paths as blockers. Track later design trials separately. Native apps, M6 World Timeline, the later unified to-do redesign, and Later Scenarios (including the dedicated Scenarios tab and personal scenario authoring) are outside the M4 shipping scope. Do not add a screen for a backend-only capability.

| Start without a deep link | Complete the task | Check the neighboring path |
|---|---|---|
| Find a conversation and a quoted source | Compose a Korean draft with an attachment and quote. Answer another agent's question and return. Verify the original draft, destination, and reading position. | Check an explicit approval separately. Cancel a quote and return to the latest message. |
| Open To-dos and inspect a goal | Direct one change to that goal, interrupt the response, and retry. Verify one effect on the next result. | Check another goal, a waiting approval, and the next ordinary message for unintended changes. |
| Find a result in the Desk | Reopen the same version from chat and the goal. Reuse its tool with new data. | Reenter through search. Verify the original data and access scope stayed intact. |
| Open Feed and find a recommendation | Inspect the source, discuss it, and return to the same card. Trace an explicit goal change through the Desk. | Reuse [the two live public sources and recovery evidence](https://github.com/lina-system/lina/issues/824) only for the same build and conditions. Check access withdrawal, filters, and scroll restoration. Separate live collection from controlled cases. |
| Find a correction and its source | Use it in later work and check the new result against the source. | Withdraw access and check another agent's search, quotation, and results for leaks. |
| Find the applicable setting | Check the scope and effective value. Where supported, change a reversible setting in a test environment and undo it. | Try read-only access, a failed save, and a concurrent change. Return to the prior task. |

1. **Observe discovery.** For each [required journey](https://github.com/lina-system/lina/issues/892), define the initial state, expected outcome, and forbidden effects. Give a first-time reviewer the task without naming the menu. Record the first choice, hesitation, wrong turns, recovery, steps, and outcome. Distinguish user observation, expert review, and automation.
2. **Measure the candidate.** Record the build commit, browser, viewport, zoom, theme, input method, data source, and exact actions. Capture each step and its accessibility tree. Compare requests, stored results, and server records with the screen. Include computed values and target dimensions for visual findings. Redact identifying data.
3. **Track and fix.** Link each defect to a reproducible issue with expected and observed behavior, severity, owner, and before evidence. Wrong recipients, data exposure, bypassed approval, duplicate effects, lost work, broken return paths, failed tasks, and violations of accessibility or shared design rules block exit. Log preferences separately. Fix the shared cause where applicable.
4. **Repeat.** After the fix, rerun the same steps with the same data and conditions. Run the adjacent path in the table and check shared components on another screen and at the other width. Keep one row per finding with the original evidence, issue, fix, retest, and remaining risk. Reopen any failure. A skipped path never counts as a pass.
5. **Decide.** The app team reruns all required tasks on the final candidate. The integration reviewer independently checks the same final candidate, even if the first pass found no defects. Require zero blockers, zero unverified required tasks, and decisions on all choices affecting those tasks. Recheck affected paths after any candidate change. For each optional improvement, record the risk, owner, rationale, follow-up issue, and review date.

The release team links the completed review and live feed evidence in the M4 row of `docs/releases/0.0.1-alpha.5.md` under the [alpha.5 release rules](../development/versioning.md#alpha-versions). Keep the M2 and M3 evidence and restore tests. Only then can the milestone owner close M4. The release owner retains the tag decision.

### Repeatable checks

From the repository root, check the documentation links and the app's verification map.

```sh
python3 scripts/ci/check_arch_doc_links.py
node app/.agents/skills/verify-lina-app/scripts/verify.mjs map
```

For a screen change, follow the [browser verification procedure](../../app/.agents/skills/verify-lina-app/SKILL.md) from `app/`. Update each affected recipe and driver. Run the synthetic journeys at 1280 and 390 CSS px and keep the step logs, screenshots, and accessibility snapshots. Exercise missing steps directly on the candidate with approved test data. A synthetic screen cannot establish delivery, persistence, or a live source.

Complete each journey at 1280 and 390 CSS px. Check Chromium and WebKit in light and dark modes. Record which checks used devices or emulation. With a detail open, resize through 1440, 1280, 1024, 901, 900, 899, 390, and 320 px and back. Check both sides of any additional transition.

Test 200% zoom, long Korean names, IME composition, the on-screen keyboard, safe areas, reduced motion, and reduced transparency. Tables may scroll within their own region. The page and primary actions must fit. Test Tab, Shift+Tab, Escape, and touch. With a screen reader, verify names, state changes, and reading order. Keep focus inside a modal, close the top layer first, and return focus to its opener or the nearest surviving control.

Use the [contrast helper](../../app/.agents/skills/verify-lina-app/scripts/contrast.mjs) on rendered colors after compositing. Require 4.5:1 for ordinary text, including placeholders, and 3:1 for large text, meaningful control edges, and focus against adjacent surfaces. Large means at least 24 px or 18.66 px at weight 700 or above. Check the focus ring visually for clipping and use a contrasting inner edge on filled controls. Check text over images or glass directly when the helper cannot judge it.

Check the reference pairs before testing the rendered screens. This command uses the same unrounded contrast calculation as the app's verification tools.

```sh
node --input-type=module <<'NODE'
import { readFileSync } from 'node:fs';
import { ratio, NORMAL, LARGE } from './app/.agents/skills/verify-lina-app/scripts/contrast.mjs';
const { light } = JSON.parse(readFileSync('docs/design/tokens.json', 'utf8'));
const rgb = name => light[name].match(/^#([a-f0-9]{2})([a-f0-9]{2})([a-f0-9]{2})$/i).slice(1).map(n => parseInt(n, 16));
const panels = ['surface', 'canvas', 'subtle', 'note', 'accent-soft', 'hover-bg'];
function check(names, backgrounds, minimum) {
  for (const name of names) for (const bg of backgrounds) {
    const value = ratio(rgb(name), rgb(bg));
    if (!(value >= minimum)) throw Error(`${name} on ${bg} has contrast ${value}`);
  }
}
check(['text', 'muted', 'accent'], panels, NORMAL);
check(['placeholder'], ['surface'], NORMAL);
check(['on-accent'], ['accent'], NORMAL);
check(['error-text'], ['error-bg', 'surface'], NORMAL);
check(['field-line', 'ring'], [...panels, 'error-bg'], LARGE);
NODE
```
