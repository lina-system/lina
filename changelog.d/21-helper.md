### Changed

- LINA Helper refuses computer-use input aimed at the windows of the LINA app and of the helper itself, and logs each refusal. LINA in a browser is not covered yet (lina#21)
- LINA Helper no longer passes on `run_script`, `replay_trajectory` and `page` actions that run code, and refuses input whose target window it cannot determine (lina#21)
- LINA Helper refuses clicks, drags and scrolls by coordinates in the foreground, in every app. By element or in the background they still work (lina#21)
