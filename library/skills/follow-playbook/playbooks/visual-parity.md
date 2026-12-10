### Visual parity
**You own pixel-exact equivalence. The baseline is the spec; do not touch it.**
1. Capture baseline screenshots across states (and target) before any migration; no baseline, no parity claim. Never modify harness/baseline or restructure components to fake a pass.
2. Migrate shared primitives first, then one component per worktree (**separate-before-serializing-shared-state**), verifying zero image diff on the real UI/CLI before running **Opening a PR**.
**Reply:** components migrated, diff results, baseline harness path, remaining work.
