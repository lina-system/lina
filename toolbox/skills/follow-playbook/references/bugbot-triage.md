# Review bot triage

Reference for `../playbooks/babysit.md` when handling review-bot threads. Judge each thread on its merits.

## Decision rubric & Learned pattern format
- `fix`: Plausible correctness, security, privacy, data loss, auth, billing, migration, idempotency, race, or shipped-behavior issue. Fix in lowest owning PR, reply with commit SHA, resolve.
- `dismiss`: Matches a documented noisy pattern and code proves no change needed. Reply with short reason, resolve.
- `ask`: Novel, high-severity, security/privacy/data-related, or ambiguous. Ask the person.
- Format: `### <short pattern name>` with `Confidence` (`candidate`, `recurring`, `strong`), `Skip when`, `Do not skip when`, `Example signal`, `Source`.

## Recurring skip candidates & Ask by default
- **Intentional UI/visual changes** (`candidate`): Skip when PR/screenshots/code make visual change explicit; not on a11y, focus, keyboard, contrast, or unintended API changes.
- **Upstack usage unseen by bot** (`candidate`): Skip when used by an upper PR in active forge stack diffs; not outside stack, on public API, or unverified.
- **Temporary parallel duplication** (`candidate`): Skip when intentionally keeping new path parallel to deleted/replaced old path; not when altering security/billing/data/API or clearly needing abstraction.
- **Existing framework/component invariant** (`candidate`): Skip when nearby shared contract/type/SSOT enforces guard; not when unverified, timing-dependent, or cross-async/state.
- **Owner-declared follow-up** (`candidate`): Skip when PR owner marks known follow-up, behavior isn't worsened, and risk is low; not without owner input, medium/high risk, or new regression.
- **Self-withdrawn/false-positive rule** (`recurring`): Skip when bot explicitly withdraws/marks compliant and locally verified; not on unexplained human "false positive" on high-risk issues.
- **Ask by default:** Never auto-skip security, privacy, auth, billing, data retention, training-data, permission-boundary, high-severity, migration, schema, idempotency, concurrency, cross-system behavior, or small risk-reducing fixes. Treat past human dismissals on security/data-flow as owner calls.

## Candidate learnings
- **Manual native-browser reimplementations** (`candidate`): Default `fix` for JS sticky/scroll/hit-testing warnings (wheel `deltaMode`, touch pans, scroll-chaining, tap slop, observer/React races).
- **Contract-test drift claims** (`candidate`): Run the prose-pinning test on the PR tip first (red = `fix`, green = `dismiss`).
- **Stale security-review finding fixed later in PR** (`candidate`): Skip when a later commit on PR tip adds the authz/validation with tests; not if no-op, after side effect, or lacking principal coverage.
- **Widening a narrow error condition** (`candidate`): Skip requests to broaden narrow errno checks (like `ENOENT`) into catch-alls that mask real failures; not if same-category errno (`EACCES`) is missed or retry is idempotent and surfaces original error.
