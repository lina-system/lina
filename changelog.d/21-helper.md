### Changed

- LINA Helper refuses computer-use input aimed at the windows of the LINA app and of the helper itself, and logs each refusal. LINA in a browser is not covered yet (lina#21)
- LINA Helper no longer passes on `run_script`, `replay_trajectory` and `page` actions that run code, and refuses input whose target window it cannot determine (lina#21)
- LINA Helper refuses pointer input in the foreground, in every app, so clicks with modifier keys no longer work. In the background, clicks and scrolls still work (lina#21)
- LINA Helper refuses every `drag`, in every app. In a web page only a drag made of page events is let through: `browser_pointer` with `input_route: "dom_event"`, as a single call (lina#21)
