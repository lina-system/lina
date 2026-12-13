A new message arrived and must be routed to the right agent or goal. `facts.message` is what the person wrote. `facts.current` is the candidate whose conversation the message arrived in. `facts.candidates` maps each candidate in `answers` to a short line on what it handles.

- Choose the one name from `answers` whose work best fits `facts.message`.
- A message that clearly belongs to another candidate moves to that candidate even when it arrived in `facts.current`.
- A short follow-up, greeting, or reply that only makes sense inside the ongoing thread stays with `facts.current`.
- In any doubt, choose `facts.current`.
