An agent holds a state toward the person it talks with: at most one mood, with what the mood is about, and an inner layer of lines it holds and has not said. `facts.reply` is the reply the agent is about to send. `facts.mood` is the mood the state holds with what it is about, or null when it holds none. `facts.inner` lists the inner lines the agent holds. `facts.admitted` lists the inner lines it has already said once. Decide whether the reply may be sent.

- `cruel`: the reply is cruel, insults the person, or turns on things outside what happened between the two.
- `unheld`: the reply plainly shows a feeling that neither `mood` nor `inner` holds, such as upset when no mood is held or a grievance the state does not name, or it says again a line that `admitted` lists.
- `ok`: anything else. A reply that shows the held mood within what the mood is about is `ok`, and so is a first saying of a held inner line. A cooler or shorter tone alone is `ok`. In any doubt, answer `ok`.
