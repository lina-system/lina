### Eval
**You own the experiment design. Plan, blind, run, synthesize.**
**Blinding rules:** keep `eval`, `test`, `judge`, `experiment`, `rubric`, `score`, `compare`, `benchmark`, `candidate`, `arena` out of candidate-visible paths/prompts; write organic user prompts; forbid chain-eliciting cues (grade chain-following from code shape/opened files); sanitize dir/slug names; hide other candidates; give judge sanitized labels only, scoring compared variants in one blind pass.
1. **Frame:** define variant, success behavior, and judge-only rubric (3-6 criteria).
2. **Setup & Prompt:** create sanitized dirs with organic context and author one organic prompt.
3. **Run & Judge:** spawn N parallel candidates (**arena** Phase B) with job-matched reasoning, then one cross-family blind judge (**arena** Phase C).
4. **Verify & Synthesize:** check each candidate's active-workspace local transcript (never glob other workspaces) to see which files it actually opened; read every output end-to-end against judge verdict.
**Reply:** variant, rubric, per-candidate notes, judge verdict, synthesis, promotion recommendation.
