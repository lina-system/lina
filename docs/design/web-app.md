# Web app design and M4 review

> Architecture: [Client-core UX contract](../../ARCHITECTURE.md#client-core-ux-contract)

Keep one task in view. A person can inspect a related item, act on it, and return to the same place with their draft intact. The [design decision](https://github.com/lina-system/lina/issues/885) takes its visual cues from the sentence-first scenario example. Applying that page's dimensions to the whole app would change chat alignment, shrink touch targets, and leave some controls hard to see.

## Shared design tokens

[Token values](tokens.json) are the single reference for design reviews. Sizes use CSS pixels, line heights are multipliers, and padding follows CSS order. The [current app stylesheet](../../app/src/design/tokens.css) supplies the running app. A reference change alone has no effect on a screen.

| Group | Where to use it | How it fits the app |
|---|---|---|
| `light` | `canvas` behind the workspace, `surface` on panels, `text` and `muted` for content, `accent` with `on-accent` for the primary action | Map to `--bg-2`, `--bg`, `--label`, `--label-2`, and the appropriate `--accent` or `--accent-fill` role. Check foreground and fill separately. Preserve agent identities and status colors. |
| `type` | Body, panel heading, supporting text, button, and sentence input | Small text and buttons inherit body leading. The heading has its own tracking. Keep the app's Korean font fallbacks, `--text-body` and `--text-small` for established reading surfaces. Keep Korean words together and break long unspaced strings as needed. |
| `space`, `shape` | Gaps, padding, and corners of forms, panels, and notes | Reuse matching `--gap` and `--inset` roles. Keep row, control, box, and chat radii distinct. A panel radius does not override every `--r-box` or `--r-card`. |
| `interaction`, `reducedMotion` | Minimum control heights, hover, press, focus, selection, and timing | Keep a visible shape or mark on the current item. Distinguish disabled and pending states by behavior and accessible state. Under reduced motion, remove movement and transitions while keeping progress readable. |

The light colors and form metrics come from the rendered panel and its styles. The form body uses 14 px. Keep the existing 15 px desktop and 17 px phone reading sizes. The 41 px primary action is a visual minimum. On touch screens, retain the app's 44 px target. Use the primary button's actual fill as the accent.

Three values in `light` replace measured colors that fail contrast on white. The original placeholder `#78858f` reached 3.78:1, the field edge `#d6dfe2` reached 1.35:1, and the focus ring `#6198eb` reached 2.92:1. Use `placeholder` on `surface`, `field-line` for an interactive boundary, and `ring` for keyboard focus. Reserve `divider` for decoration. The inner focus edge, selection mark, touch minimum, and reduced motion are accessibility requirements for the app. Remove the 1 px press shift as well as the transition under reduced motion.

### Apply by component

1. For the [app migration](https://github.com/lina-system/lina/issues/888), record computed styles and behavior on both themes. Generate adopted CSS values from the JSON and keep existing names as aliases where the roles match. Test for drift by changing one value and checking that the comparison fails. Avoid independent copies of the palette.
2. Try shared inputs, actions, rows, and panels first. Check [shared parts](../../app/src/ui/parts.tsx), [cards](cards.md), and [rows](../../app/src/ui/rows.tsx) before adding a variant. Verify focus, hover, pressed, selected, pending, disabled, error, and success states. Pair color changes with a visible cue and an accessible name or state. Apply the verified components to one journey at a time.
3. Retain existing dark colors and the larger phone body and supporting text. On phones and coarse pointers, expand the hit area to at least `touch-min` in both dimensions, even for compact icons. Keep a larger existing minimum. Reserve space so neighboring targets never overlap. Keep phone text inputs at least as large as the narrow prompt.
4. Preserve the [chat layout](chat.md) and its [alignment tests](../../app/tests/chat-layout.spec.ts). The [centered column](https://github.com/lina-system/lina/issues/667) stays at most 760 px wide with one agent edge and the existing 8, 16, and 32 px spacing. Keep the [shared parts](https://github.com/lina-system/lina/issues/668) and their behavior. Only the composer and pending approval card use [glass](https://github.com/lina-system/lina/issues/669). Increased contrast or reduced transparency makes them solid.

If a token conflicts with an established interaction, accessibility requirement, or screen contract, preserve that contract. Record the difference with a measured example and resolve it in the component review before extending it to other screens.

### App adoption

`app/scripts/design-tokens.mjs` writes the adopted values into a marked block of the [app stylesheet](../../app/src/design/tokens.css). Its `ROLES` table names each app property and the JSON value it takes. To change an adopted value, edit `tokens.json` and run `npm run tokens` in `app/`. `npm run check:design` fails when the stylesheet and the JSON differ.

| App property | JSON value | Used for |
|---|---|---|
| `--label`, `--bg`, `--bg-2` | `light.text`, `light.surface`, `light.canvas` | Text, panels, and the page in light |
| `--accent`, `--accent-fill`, `--on-accent` | `light.accent`, `light.on-accent` | Links, text buttons, filled controls, and the words on them |
| `--separator` | `light.divider` | Decorative lines only |
| `--field-line`, `--field-line-width` | `light.field-line`, `shape.divider-width` | Edges of text fields |
| `--placeholder` | `light.placeholder` | Placeholder text |
| `--ring`, `--ring-width`, `--ring-offset`, `--focus-inner` | `light.ring`, `interaction.*` | Keyboard focus, and its edge inside a filled row |
| `--error-text` | `light.error-text` | Field and save errors |
| `--touch-min` | `interaction.touch-min` | `--hit` on phones |
| `--motion-duration` | `interaction.duration` | `--motion`, which reduced motion sets to 0 ms |

The app keeps its own value in these places:

- **Dark.** `tokens.json` has no dark colors. Dark keeps the app's palette. Each role that the JSON adds in light gets a dark value with the same contrast minimum.
- **`--label-2`.** `light.muted` reaches 4.31:1 on a chip fill over the sidebar, below 4.5:1. The app's secondary gray stays.
- **State words.** The state red and orange fail 4.5:1 as text on white (3.55:1 and 2.2:1). Words use `--red-text` and `--orange-text`, darker shades with the same hue. Marks and fills keep `--red` and `--orange`.
- **Focus offset.** Rows in clipped lists draw the ring inside their edge, because an outer ring would be cut off. Cards and standalone toggles use `--ring-offset`.
- **Type, spacing, radii, and fills.** The app keeps its font stack with Korean fallbacks, 1.35 body leading, 15 px and 17 px reading sizes, row and control radii, and `--fill` for hover and chips. The chat layout tests measure these values. `referenceLayout` and `layoutTrial` describe comparison pages and do not set app values.

`app/scripts/check-design-values.mjs` fails on a color or font family written outside `tokens.css`, and on a `var()` reference that nothing defines. Each remaining literal is listed in [value exceptions](../../app/src/design/value-exceptions.json) with its reason and count: media viewers, glass highlights, and fallbacks that are never painted. With `--inventory`, the script prints each file's token references and literal colors, pixel sizes, and radii.

`app/scripts/design-tokens.test.ts` checks the token pairs in light and dark (4.5:1 for text, 3:1 for field edges and focus). It also proves that each check fails after a deliberate change to one value.

## One item in the center

For the [screen review](https://github.com/lina-system/lina/issues/887), inventory and verify every supported screen and overlay on the live app, including its entry points, main action, target, and return path. On desktop, use the selected 248 px navigation sidebar with a clear two-line agent name and preview hierarchy, an active selection kept visible in short windows, and matching dark-mode contrast. The selected conversation, list, document, or tool gets the main area. Open a related item only on request, a direct link, or restoration of a previous selection. Reuse [one detail frame](https://github.com/lina-system/lina/issues/68). Keep the bell and device controls reachable. Preserve the [work-only build](../../app/README.md#work-only-install) and its limited destinations.

Order the sidebar from top to bottom along one axis: actions and work at the top, moving down toward personal foundations and identity (`Tasks -> Conversations -> My Results -> My Environment -> Me`). Frequently used entry points sit higher; destinations closer to personal assets, devices, settings, or identity sit lower. Place future menu entries by this rule rather than ad-hoc grouping. Concretely, primary task destinations (Search, To-dos, Scenarios, Feed, and Timeline) sit at the top, followed by agent conversations. The bottom group is anchored from top to bottom as Desk (kept at the same item size as top-level task entries for frequent access, but positioned at the bottom as the home for accumulated results rather than a starting task), Settings and Nodes below it in a compact single-row bar, and the user avatar and name for the current account at the very bottom (not styled as a peer menu item). Mirror the same section order in the compact phone menu.

Shared tokens, controls, and the navigation shell unify the app, while each surface (Scenarios, Feed, Timeline, Desk, and Talk) uses the layout, image treatment, and information density that fit its own task instead of copying Scenarios' card and illustration grid onto Feed or Timeline.

| Place | Responsibility and observable result |
|---|---|
| Talk | Compose, search, and quote in the current conversation. Preview a source before sending. Opening a goal or reading activity leaves the draft and its destination unchanged. |
| Goal | Coordinate work and show the plan, verified progress, and result. An explicit instruction reaches the selected goal once. Distinguish receipt from a change in the resulting work. |
| To-dos | Open the original task, question, approval, or goal from the existing list. Only a decision on the approval card itself can settle an action on the approval floor. |
| Desk | Open materials and the tools that perform work. The same tool opened from a chat, goal, or Desk retains its identity, data, version, and access checks. |
| Feed | Read one person's [personal feed](https://github.com/lina-system/lina/issues/807) across agents ([search and resume](https://github.com/lina-system/lina/issues/821)). Show the source, time, and reason. Discussion opens a private draft. Reading, hiding, or quoting a card leaves pending decisions alone. Keep this M4 Feed separate from the M6 World [Timeline](https://github.com/lina-system/lina/issues/338). |
| Settings | Inspect the active setting and its scope. Preserve the referring task when a connection needs attention. Connecting an account grants no approval for a later action. |

Verify the selected desktop navigation baseline (248 px sidebar, clear two-line agent hierarchy, and the `Tasks -> Conversations -> My Results -> My Environment -> Me` vertical order with bottom Desk, compact Settings/Nodes row, and user account) on the live app in the [screen review](https://github.com/lina-system/lina/issues/887) without adding unapproved permanent menu entries. Compare options for addressing a goal and placing panels using the [goal journey](https://github.com/lina-system/lina/issues/793) and fit tests. Record the alternatives, evidence, recommendation, and owner's decision. The [goal composer proposal](https://github.com/lina-system/lina/pull/795) and its [interaction design](https://github.com/lina-system/lina/issues/800) remain separate decisions.

When scenarios are available, Scenarios is a dedicated top-level task tab, and chat entry (such as the composer **+**) opens the same [catalog](https://github.com/lina-system/lina/issues/852). Desk stays anchored in the bottom personal-foundation group for files, tools, and results. Scenarios represent general-purpose task procedures whose specific subject and parameters are supplied at run time; show the supported steps before asking for this run's values. Keep [personal scenario authoring](https://github.com/lina-system/lina/issues/897) separate and outside M4: start with a sentence, then review and correct the proposed steps before saving, without running the procedure or changing an official entry. Both Later Scenarios features remain outside M4 shipping scope.

### Resize and return

Preserve the [navigation stack](../../app/.agents/skills/verify-lina-app/features/phone-nav.md) and [chat sidebar history](../../app/.agents/skills/verify-lina-app/features/sidebar.md). The web app switches layout at 900 px. Show detail beside the selection when it fits and in a sheet when space is tight. In chat, the panel's back control pops one item. Browser Back leaves the open sidebar for the conversation. Closing a sheet restores the originating selection, reading position, and focus. A new message never takes focus from a draft.

`referenceLayout` describes the comparison page. Its compact and narrow rules apply in order, with one column at the narrow size. Its outer width and breakpoints do not set app navigation or chat width.

`layoutTrial` sets the selected 248 px desktop navigation width (`nav-width`) and split-layout candidates for the [fit comparison](https://github.com/lina-system/lina/issues/831). Compare the 248 px sidebar (with two-line agent hierarchy, bottom Desk, compact Settings/Nodes row, user account, active selection kept visible in short windows, and dark-mode contrast) against a compact rail and on-demand detail on the same tasks. The trial split (`split-min` at 1180 px) starts at the sum of navigation (248 px), two gutters (56 px), minimum work width (532 px), and detail (344 px). Account for dividers, zoom, and actual text before deciding whether it fits. Collapse navigation first, then show one surface with a way back. Preserve an explicit collapse separately from a temporary one. The trial work width applies to forms only. Testing the fit does not require shipping the later compact-rail proposal before the live-app review. Record where each option clips, hides a control, or costs a return step before locking final split dimensions.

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

The release team links the completed review and live feed evidence in the M4 row of `docs/releases/0.0.1-alpha.5.md` under the [alpha.5 release rules](../versioning.md#alpha-versions). Keep the M2 and M3 evidence and restore tests. Only then can the milestone owner close M4. The release owner retains the tag decision.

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
