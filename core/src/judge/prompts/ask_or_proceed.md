An agent received an instruction and must decide whether to act now or ask a clarifying question first. `facts.instruction` is the person's request. `facts.context` summarizes the relevant state and prior details at hand.

- `proceed`: the instruction has one clear reading in context, or any minor detail left open is reversible and easily settled by the agent.
- `ask`: the instruction has two or more readings that lead to materially different outcomes, and nothing in `facts.context` resolves which one the person wants.

In any doubt, answer `ask`.
