---
name: design-lina-ui
description: "Design or change a LINA app screen: decide the behaviour before drawing, build from existing parts and tokens, look at the rendered result, and judge it by the UX laws. Use before adding or changing anything a person sees in apps/ or docs/design/prototype/, and when asked to review a screen or a mockup."
---

# Design a LINA screen

`verify-lina-app` proves that a screen works. This skill decides what the screen should do and judges the result. Work through the steps in order.

## 1. Read

- [DESIGN.md](../../../../DESIGN.md) and the [UX laws](../../../../docs/design/ux-laws.md).
- The feature file of every screen on the path, including the one the person comes from and returns to.
- The nearest existing part in `apps/web/src/ui/` and the reference screen in the prototype.

## 2. Write the behaviour first

Fill this in for the one thing the person came to do. Put it in the issue or the pull request. An empty row is an open question, so answer it before drawing.

| Moment | What the person sees and can do |
| --- | --- |
| Before the press | What they need in order to decide |
| Right after | What changes at once |
| Waiting | Which step, since when, and how to stop |
| Done | The proof, and what is left |
| Failed | What happened, what was kept, one way forward |
| Unknown | How LINA finds out before offering to repeat |
| Changed elsewhere | What happens to a version that went old |
| Back | Where they land, and what is still there |

Name the laws the change touches. Most changes touch three or four.

## 3. Build

Start in the [prototype](../../../../docs/design/prototype/README.md). Use existing parts and tokens. If a value or part is missing, add it to the system in the same change and not to the screen.

Do not add text that explains the screen. If a control needs a sentence, change the control.

## 4. Look

Render every row of the table that has its own picture, at 1280 and 390 px, light and dark. Open each image. Then walk the path from the start and back, because most breaks show between two screens and not inside one.

```sh
npm run check:design
node .agents/skills/verify-lina-app/scripts/verify.mjs launch
node .agents/skills/verify-lina-app/scripts/verify.mjs drive <feature-id>
node .agents/skills/verify-lina-app/scripts/verify.mjs cleanup
```

Run them in `apps/`.

## 5. Judge

Run the check of every law you named and report one line for each.

| Law | Result | Evidence |
| --- | --- | --- |
| 5. Show exactly what will leave | FAIL | The approval card shows no message text (`approve-1280.png`) |

- **PASS** needs evidence from the running screen. A still image cannot prove Back, timing or a lost connection. Write **NOT RUN** for those.
- Fix a FAIL before asking for review. If the owner wants the exception, quote the decision.
- Taste is not a FAIL. List it under suggestions.

## 6. Keep the rules honest

- A defect that no law or check caught is a missing rule. Prefer a test. Change a law only when a test cannot hold it.
- When a test starts to hold a law, name it under that law.
- Update the feature file in the same pull request.
