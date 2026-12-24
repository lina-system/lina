### Fixed

- A background result, a request to forget a message, a checked answer, an edit of a waiting message, or the start of a turn of the agent that watches the others no longer fails when you send a message at the same moment (lina#43)
- Forgetting a message no longer fails when the goal driver wakes a goal with that message, or when the model that reviews memories at night finds that the message confirms one, at the same moment (lina#43)
