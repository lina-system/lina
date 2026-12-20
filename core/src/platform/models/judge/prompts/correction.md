After an agent answered or acted, the person replied, and the system must decide whether the reply corrects the agent for a later learning review. `facts.agent_last` describes the agent's last act or answer. `facts.message` is the person's reply.

- `no_correction`: the person accepts the work, gives thanks, declines an optional offer, asks a follow-up question, or makes a new request without pointing out a mistake or unwanted behavior by the agent. In doubt, answer `no_correction`.
- `correction`: the person points out that something the agent said or did was wrong, missed an instruction, used the wrong approach, or should have been done differently.
