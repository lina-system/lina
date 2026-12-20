A run is already in progress when the person sends a new message. `facts.run` describes what the active run is doing. `facts.message` is the person's message. Decide how the message relates to the active run.

- `steer`: the message adjusts the active run's scope, constraints, inputs, or direction while letting it continue.
- `stop`: the message cancels, halts, or abandons the active run.
- `other`: the message is about a different topic, asks an unrelated question, or gives a plain acknowledgment that does not change the run.

In any doubt, answer `other`.
