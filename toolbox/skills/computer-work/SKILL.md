---
name: computer-work
disable-model-invocation: true
description: "The browser kit's method for desktop apps: read the window as a tree of controls, act on a control by its id, send keys only to the window you focused, and read the result back before the next step."
---
Work in desktop apps through the desktop actions of the `browser` tool, for a step that has no web page.

## Workflow

1. Read `desktop_tree` first. Name every window and control by the id it prints, never by a title.
2. Press, toggle or open a control with `desktop_do` and an action the tree lists for it. Set a whole field with `desktop_set_text`.
3. For keys and typed text, `desktop_focus` the window you mean, then `desktop_key` or `desktop_type`. Use `desktop_click` only for a control that offers no action.
4. Read the tree again after each step, and go on only when it shows what the step was for.
5. Record each value you read and each change you made as [browser-record](../browser-record/SKILL.md) says, with `app:<name>` as the page. A change in an app follows the same rules as [a change of a site](../browser-work/SKILL.md#changing-a-site).

## Rules

- After a person gives the desktop back, every earlier id is gone: read the tree again.
- A step only the person can do, such as typing a passphrase or approving a system prompt, goes to them with `hand_off`. Never guess a secret.
- Work only in the apps the task names. Change no setting of the machine.
