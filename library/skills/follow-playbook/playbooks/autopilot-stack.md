### Autopilot-stack
Run `playbooks/autopilot-full.md`, stopping at verified without merging:
1. **In place of step 5, stop at verified:** hand green, verified PRs to the person; nobody pushes after handoff without go. Name this file in every audit tick prompt.
2. **Stack only when building on another PR** (`playbooks/opening-a-pr.md`): rebase stack root onto trunk and upper PRs onto parent branches; unchanged `git patch-id` preserves a verdict.
**Reply:** each PR with its verdict in place of what merged.
