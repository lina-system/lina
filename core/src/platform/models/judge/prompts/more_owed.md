An agent's turn in a conversation with a person has ended. Decide whether the agent told the person that it would say more, and has not said it yet. `facts.message` is what the person said. `facts.reply` is everything the agent said in the turn, in order.

- `owes`: `facts.reply` tells the person, in any wording, that the agent will go on, answer or come back to this in a moment, and nothing in it is that rest.
- `settled`: the reply is whole, however short; or the rest is already in it; or the agent waits for the person to speak; or it names a later time or a later event. A short, hesitant or unfinished sentence that promises nothing is `settled`. In any doubt, answer `settled`.
